use crate::protocol::{FramePoints, LookImageWire};
use base64::Engine;
use image::{imageops::FilterType, ImageBuffer, RgbaImage};
use pipewire as pw;
use pw::{properties::properties, spa};
use serde_json::{json, Value};
use std::io::Cursor;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub trait PipeWireBackend: Send + Sync {
    fn connected(&self) -> bool;
    fn latest_frame(&self) -> Option<CapturedFrame>;
    fn stop(&self);
}

pub struct PipeWireStreamHandle {
    frame: Arc<RwLock<Option<CapturedFrame>>>,
    connected: Arc<AtomicBool>,
    quit_tx: pw::channel::Sender<()>,
}

impl PipeWireStreamHandle {
    pub fn start(fd: OwnedFd, node_id: u32) -> Result<Self, String> {
        let frame: Arc<RwLock<Option<CapturedFrame>>> = Arc::new(RwLock::new(None));
        let frame_clone = Arc::clone(&frame);
        let connected = Arc::new(AtomicBool::new(false));
        let stream_connected = Arc::clone(&connected);
        let (quit_tx, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        std::thread::Builder::new()
            .name("choco-pi-pipewire".to_string())
            .spawn(move || {
                run_pipewire_loop(
                    fd,
                    node_id,
                    frame_clone,
                    &stream_connected,
                    quit_rx,
                    ready_tx,
                );
                stream_connected.store(false, Ordering::Release);
            })
            .map_err(|e| format!("spawn pipewire thread: {e}"))?;

        ready_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "PipeWire thread startup timed out".to_string())??;

        Ok(Self {
            frame,
            connected,
            quit_tx,
        })
    }
}

impl PipeWireBackend for PipeWireStreamHandle {
    fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    fn latest_frame(&self) -> Option<CapturedFrame> {
        if !self.connected() {
            return None;
        }
        self.frame.read().ok().and_then(|guard| guard.clone())
    }

    fn stop(&self) {
        let _ = self.quit_tx.send(());
    }
}

impl Drop for PipeWireStreamHandle {
    fn drop(&mut self) {
        let _ = self.quit_tx.send(());
    }
}

#[derive(Default)]
struct StreamState {
    format: spa::param::video::VideoInfoRaw,
    has_format: bool,
}

fn run_pipewire_loop(
    fd: OwnedFd,
    node_id: u32,
    frame_store: Arc<RwLock<Option<CapturedFrame>>>,
    connected: &Arc<AtomicBool>,
    quit_rx: pw::channel::Receiver<()>,
    ready_tx: std::sync::mpsc::Sender<Result<(), String>>,
) {
    pw::init();
    let Ok(mainloop) = pw::main_loop::MainLoopRc::new(None) else {
        let _ = ready_tx.send(Err("failed to create PipeWire main loop".to_string()));
        return;
    };
    let Ok(context) = pw::context::ContextRc::new(&mainloop, None) else {
        let _ = ready_tx.send(Err("failed to create PipeWire context".to_string()));
        return;
    };
    let Ok(core) = context.connect_fd_rc(fd, None) else {
        let _ = ready_tx.send(Err("failed to connect PipeWire remote fd".to_string()));
        return;
    };

    let mainloop_quit = mainloop.clone();
    let _quit_attach = quit_rx.attach(mainloop.loop_(), move |_| {
        mainloop_quit.quit();
    });

    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
    };
    let Ok(stream) = pw::stream::StreamBox::new(&core, "choco-pi-screencast", props) else {
        let _ = ready_tx.send(Err("failed to create PipeWire stream".to_string()));
        return;
    };

    let connected = Arc::clone(connected);
    let _listener = stream
        .add_local_listener_with_user_data(StreamState::default())
        .state_changed(move |_, _, _, state| {
            connected.store(
                matches!(
                    state,
                    pw::stream::StreamState::Paused | pw::stream::StreamState::Streaming
                ),
                Ordering::Release,
            );
        })
        .param_changed(|_, state, id, param| {
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Some(param) = param else {
                return;
            };
            if let Ok((media_type, media_subtype)) = spa::param::format_utils::parse_format(param) {
                if media_type == spa::param::format::MediaType::Video
                    && media_subtype == spa::param::format::MediaSubtype::Raw
                    && state.format.parse(param).is_ok()
                {
                    state.has_format = true;
                }
            }
        })
        .process(move |stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            if !state.has_format {
                return;
            }
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let chunk = data.chunk();
            let stride = chunk.stride() as usize;
            let size = chunk.size() as usize;
            let offset = chunk.offset() as usize;
            let width = state.format.size().width;
            let height = state.format.size().height;
            if width == 0 || height == 0 || size == 0 {
                return;
            }
            if let Some(slice) = data.data() {
                if offset + size <= slice.len() {
                    if let Some(rgba) = convert_frame_to_rgba(
                        &slice[offset..offset + size],
                        width,
                        height,
                        stride,
                        state.format.format(),
                    ) {
                        if let Ok(mut guard) = frame_store.write() {
                            *guard = Some(CapturedFrame {
                                width,
                                height,
                                rgba,
                            });
                        }
                    }
                }
            }
        })
        .register();

    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBx,
            spa::param::video::VideoFormat::RGBA,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 30, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 120, denom: 1 }
        ),
    );
    let values: Vec<u8> = match spa::pod::serialize::PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    ) {
        Ok((cursor, _)) => cursor.into_inner(),
        Err(e) => {
            let _ = ready_tx.send(Err(format!("serialize PipeWire pod: {e:?}")));
            return;
        }
    };
    let Some(pod) = spa::pod::Pod::from_bytes(&values) else {
        let _ = ready_tx.send(Err("invalid PipeWire pod bytes".to_string()));
        return;
    };
    let mut params = [pod];
    if let Err(e) = stream.connect(
        spa::utils::Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    ) {
        let _ = ready_tx.send(Err(format!("connect PipeWire stream: {e}")));
        return;
    }
    let _ = ready_tx.send(Ok(()));
    mainloop.run();
}

fn convert_frame_to_rgba(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    format: spa::param::video::VideoFormat,
) -> Option<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let row_stride = if stride >= w * 4 { stride } else { w * 4 };
    if raw.len() < row_stride * h {
        return None;
    }
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_row = &raw[y * row_stride..y * row_stride + w * 4];
        let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let i = x * 4;
            match format {
                spa::param::video::VideoFormat::BGRx => {
                    dst_row[i] = src_row[i + 2];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i];
                    dst_row[i + 3] = 255;
                }
                spa::param::video::VideoFormat::BGRA => {
                    dst_row[i] = src_row[i + 2];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i];
                    dst_row[i + 3] = src_row[i + 3];
                }
                spa::param::video::VideoFormat::RGBx => {
                    dst_row[i] = src_row[i];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i + 2];
                    dst_row[i + 3] = 255;
                }
                _ => {
                    dst_row[i..i + 4].copy_from_slice(&src_row[i..i + 4]);
                }
            }
        }
    }
    Some(out)
}

pub fn crop_frame(frame: &CapturedFrame, crop: Option<&FramePoints>, scale: f64) -> CapturedFrame {
    let Some(rect) = crop else {
        return frame.clone();
    };
    let sx = (rect.x * scale).round().max(0.0) as u32;
    let sy = (rect.y * scale).round().max(0.0) as u32;
    let sw = (rect.w * scale).round().max(1.0) as u32;
    let sh = (rect.h * scale).round().max(1.0) as u32;
    if sx >= frame.width || sy >= frame.height {
        return frame.clone();
    }
    let cw = sw.min(frame.width - sx);
    let ch = sh.min(frame.height - sy);
    let mut out = vec![0u8; (cw * ch * 4) as usize];
    for row in 0..ch {
        let src_start = (((sy + row) * frame.width + sx) * 4) as usize;
        let dst_start = ((row * cw) * 4) as usize;
        let len = (cw * 4) as usize;
        out[dst_start..dst_start + len].copy_from_slice(&frame.rgba[src_start..src_start + len]);
    }
    CapturedFrame {
        width: cw,
        height: ch,
        rgba: out,
    }
}

pub fn encode_look_image(
    frame: &CapturedFrame,
    max_dimension: Option<u32>,
) -> Result<LookImageWire, String> {
    let img: RgbaImage = ImageBuffer::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| "invalid RGBA buffer dimensions".to_string())?;
    let resized = if let Some(max_dim) = max_dimension {
        let longest = frame.width.max(frame.height);
        if longest > max_dim && max_dim > 0 {
            let ratio = f64::from(max_dim) / f64::from(longest);
            let nw = ((f64::from(frame.width) * ratio).round() as u32).max(1);
            let nh = ((f64::from(frame.height) * ratio).round() as u32).max(1);
            image::imageops::resize(&img, nw, nh, FilterType::Triangle)
        } else {
            img
        }
    } else {
        img
    };
    let width = resized.width();
    let height = resized.height();
    let rgb = image::DynamicImage::ImageRgba8(resized).into_rgb8();
    let mut bytes = Vec::new();
    let mut cursor = Cursor::new(&mut bytes);
    image::DynamicImage::ImageRgb8(rgb)
        .write_to(&mut cursor, image::ImageFormat::Jpeg)
        .map_err(|e| format!("jpeg encode: {e}"))?;
    let jpeg_base64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(LookImageWire {
        jpeg_base64,
        mime_type: "image/jpeg".to_string(),
        width,
        height,
    })
}

pub fn drag_region_rects(path: &[(f64, f64)]) -> Vec<FramePoints> {
    let mut points: Vec<(f64, f64)> = Vec::new();
    for pair in path.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let dist = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
        let steps = (dist / 32.0).ceil().max(1.0) as usize;
        for step in 0..=steps {
            let t = (step as f64) / (steps as f64);
            points.push((x0 + (x1 - x0) * t, y0 + (y1 - y0) * t));
        }
    }
    if points.is_empty() {
        points.extend_from_slice(path);
    }
    points
        .into_iter()
        .map(|(x, y)| FramePoints {
            x: x - 32.0,
            y: y - 32.0,
            w: 64.0,
            h: 64.0,
        })
        .collect()
}

pub fn compare_target_regions(
    before: &CapturedFrame,
    after: &CapturedFrame,
    regions: &[FramePoints],
    scale: f64,
) -> Value {
    if before.width != after.width || before.height != after.height {
        return json!({
            "pixelCheck": "compared",
            "pixelChange": true,
            "pixelChangeOutsideTarget": false,
            "pixelRegionParts": regions.len(),
        });
    }
    let w = before.width as usize;
    let h = before.height as usize;
    let scaled: Vec<(i32, i32, i32, i32)> = regions
        .iter()
        .map(|r| {
            let x0 = (r.x * scale).floor() as i32;
            let y0 = (r.y * scale).floor() as i32;
            let x1 = ((r.x + r.w) * scale).ceil() as i32;
            let y1 = ((r.y + r.h) * scale).ceil() as i32;
            (x0, y0, x1, y1)
        })
        .collect();

    let mut inside_changed = 0usize;
    let mut outside_changed = 0usize;
    let stride = 2usize;
    for y in (0..h).step_by(stride) {
        for x in (0..w).step_by(stride) {
            let idx = (y * w + x) * 4;
            let dr = (i16::from(before.rgba[idx]) - i16::from(after.rgba[idx])).abs();
            let dg = (i16::from(before.rgba[idx + 1]) - i16::from(after.rgba[idx + 1])).abs();
            let db = (i16::from(before.rgba[idx + 2]) - i16::from(after.rgba[idx + 2])).abs();
            if dr + dg + db < 24 {
                continue;
            }
            let xi = x as i32;
            let yi = y as i32;
            let in_target = scaled
                .iter()
                .any(|&(x0, y0, x1, y1)| xi >= x0 && xi < x1 && yi >= y0 && yi < y1);
            if in_target {
                inside_changed += 1;
            } else {
                outside_changed += 1;
            }
        }
    }
    let pixel_change = inside_changed >= 4;
    let outside_change = outside_changed >= 8;
    json!({
        "pixelCheck": "compared",
        "pixelChange": pixel_change,
        "pixelChangeOutsideTarget": outside_change,
        "changeOutsideTarget": !pixel_change && outside_change,
        "pixelRegionParts": regions.len(),
    })
}

#[cfg(test)]
pub fn solid_test_frame(width: u32, height: u32, rgba: image::Rgba<u8>) -> CapturedFrame {
    let mut buf = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        buf.extend_from_slice(&rgba.0);
    }
    CapturedFrame {
        width,
        height,
        rgba: buf,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn distinguishes_inside_and_outside_target_pixel_changes() {
        let before = solid_test_frame(200, 200, Rgba([20, 20, 20, 255]));
        let mut after_outside = before.clone();
        for y in 150..180 {
            for x in 150..180 {
                let i = ((y * 200 + x) * 4) as usize;
                after_outside.rgba[i] = 240;
            }
        }
        let target = [FramePoints {
            x: 10.0,
            y: 10.0,
            w: 40.0,
            h: 40.0,
        }];
        let res = compare_target_regions(&before, &after_outside, &target, 1.0);
        assert_eq!(res["pixelChange"], false);
        assert_eq!(res["pixelChangeOutsideTarget"], true);
        assert_eq!(res["changeOutsideTarget"], true);

        let mut after_inside = before.clone();
        for y in 15..35 {
            for x in 15..35 {
                let i = ((y * 200 + x) * 4) as usize;
                after_inside.rgba[i] = 240;
            }
        }
        let res2 = compare_target_regions(&before, &after_inside, &target, 1.0);
        assert_eq!(res2["pixelChange"], true);
    }

    #[test]
    fn drag_region_follows_segments_not_bounding_box() {
        let rects = drag_region_rects(&[(0.0, 0.0), (200.0, 200.0)]);
        assert!(rects.len() >= 9);
        let top_right_covered = rects
            .iter()
            .any(|r| 180.0 >= r.x && 180.0 < r.x + r.w && 10.0 >= r.y && 10.0 < r.y + r.h);
        assert!(!top_right_covered);
    }
}
