use crate::protocol::{AppBlocklist, BridgeError, HELPER_APP_ID};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

const MAX_ANCESTRY_DEPTH: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: i32,
    pub ppid: i32,
    pub comm: String,
    pub exe_path: Option<String>,
    pub app_id: Option<String>,
    pub attribution_method: Option<String>,
}

pub fn parse_proc_stat_ppid_and_comm(stat_content: &str) -> Option<(String, i32)> {
    let open = stat_content.find('(')?;
    let close = stat_content.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = stat_content[open + 1..close].to_string();
    let rest = stat_content[close + 1..].trim_start();
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    let ppid = fields.next()?.parse::<i32>().ok()?;
    Some((comm, ppid))
}

pub fn unescape_systemd_unit(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 2..i + 4]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_cgroup_app_id(cgroup_content: &str) -> Option<(String, String)> {
    for line in cgroup_content.lines() {
        let path = line.splitn(3, ':').nth(2)?;
        for segment in path.split('/').rev() {
            if let Some(rest) = segment.strip_prefix("app-flatpak-") {
                let id = rest.rsplit_once('-').map_or(rest, |(head, _)| head);
                let id = id.trim_end_matches(".scope").trim_end_matches(".service");
                if !id.is_empty() {
                    return Some((unescape_systemd_unit(id), "flatpak_cgroup".to_string()));
                }
            }
            if let Some(rest) = segment.strip_prefix("app-") {
                let is_scope = rest.ends_with(".scope");
                let cleaned = rest.trim_end_matches(".scope").trim_end_matches(".service");
                if cleaned.is_empty() {
                    continue;
                }
                let without_launcher = if let Some((prefix, tail)) = cleaned.split_once('-') {
                    if matches!(prefix, "gnome" | "kde" | "org.kde.plasmashell" | "glib") {
                        tail
                    } else {
                        cleaned
                    }
                } else {
                    cleaned
                };
                let app_id = if is_scope {
                    without_launcher
                        .rsplit_once('-')
                        .map_or(without_launcher, |(head, suffix)| {
                            if !suffix.is_empty()
                                && suffix
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                            {
                                head
                            } else {
                                without_launcher
                            }
                        })
                } else {
                    without_launcher
                        .split_once('@')
                        .map_or(without_launcher, |(head, _)| head)
                };
                let app_id = unescape_systemd_unit(app_id);
                let app_id = app_id
                    .strip_suffix(".desktop")
                    .unwrap_or(&app_id)
                    .to_string();
                if !app_id.is_empty() {
                    return Some((app_id, "systemd_scope".to_string()));
                }
            }
        }
    }
    None
}

pub fn parse_flatpak_info_app_id(content: &str) -> Option<String> {
    let mut in_application = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_application = trimmed == "[Application]";
            continue;
        }
        if in_application {
            if let Some(name) = trimmed.strip_prefix("name=") {
                let id = name.trim();
                if !id.is_empty() {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

pub fn read_process_identity(pid: i32) -> Option<ProcessIdentity> {
    if pid <= 0 {
        return None;
    }
    let stat_path = format!("/proc/{pid}/stat");
    let stat = fs::read_to_string(stat_path).ok()?;
    let (comm, ppid) = parse_proc_stat_ppid_and_comm(&stat)?;
    let exe_path = fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned());

    let flatpak_info = fs::read_to_string(format!("/proc/{pid}/root/.flatpak-info"))
        .ok()
        .and_then(|c| parse_flatpak_info_app_id(&c));
    let (app_id, attribution_method) = if let Some(fp) = flatpak_info {
        (Some(fp), Some("flatpak_info".to_string()))
    } else if let Some((cg, method)) = fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|c| parse_cgroup_app_id(&c))
    {
        (Some(cg), Some(method))
    } else if let Some(ref exe) = exe_path {
        let base = Path::new(exe)
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned);
        (base, Some("exe_basename".to_string()))
    } else {
        (Some(comm.clone()), Some("proc_comm".to_string()))
    };

    Some(ProcessIdentity {
        pid,
        ppid,
        comm,
        exe_path,
        app_id,
        attribution_method,
    })
}

pub fn walk_ancestry_from<F>(client_pid: i32, mut read_ppid: F) -> Result<Vec<i32>, String>
where
    F: FnMut(i32) -> Option<i32>,
{
    if client_pid <= 0 {
        return Err("invalid client pid".to_string());
    }
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut current = client_pid;
    while current > 1 {
        if chain.len() >= MAX_ANCESTRY_DEPTH {
            return Err("ancestry exceeded maximum depth".to_string());
        }
        if !visited.insert(current) {
            return Err("ancestry loop detected".to_string());
        }
        chain.push(current);
        let ppid = read_ppid(current).ok_or_else(|| format!("pid {current} exited midway"))?;
        if ppid <= 0 {
            return Err(format!("invalid ppid {ppid} for pid {current}"));
        }
        current = ppid;
    }
    Ok(chain)
}

pub fn walk_kernel_ancestry(client_pid: i32) -> Result<Vec<i32>, String> {
    walk_ancestry_from(client_pid, |pid| {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        parse_proc_stat_ppid_and_comm(&stat).map(|(_, ppid)| ppid)
    })
}

fn normalized_key(value: &str) -> String {
    value
        .trim()
        .strip_suffix(".desktop")
        .unwrap_or(value.trim())
        .to_ascii_lowercase()
}

pub fn pid_is_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    Path::new(&format!("/proc/{pid}")).exists()
}

pub fn self_attribution() -> (Option<String>, String) {
    let pid = std::process::id() as i32;
    if let Some((app_id, method)) = fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|c| parse_cgroup_app_id(&c))
    {
        return (Some(app_id), method);
    }
    (None, "unattributed".to_string())
}

pub fn check_target_allowed(
    target_pid: i32,
    target_app_name: Option<&str>,
    target_bundle_id: Option<&str>,
    blocklist: Option<&AppBlocklist>,
) -> Result<(), BridgeError> {
    let self_pid = std::process::id() as i32;
    if target_pid == self_pid {
        return Err(app_blocked_error(
            target_pid,
            target_app_name.unwrap_or("linux-bridge"),
            Some(HELPER_APP_ID),
            "helper",
            None,
        ));
    }
    let identity = read_process_identity(target_pid);
    let resolved_app = target_app_name
        .map(ToOwned::to_owned)
        .or_else(|| identity.as_ref().map(|id| id.comm.clone()))
        .unwrap_or_else(|| format!("pid {target_pid}"));

    let mut candidate_ids: Vec<String> = Vec::new();
    if let Some(bundle) = target_bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
        candidate_ids.push(bundle.to_string());
    }
    if let Some(ref id) = identity {
        if let Some(ref app_id) = id.app_id {
            candidate_ids.push(app_id.clone());
        }
        candidate_ids.push(id.comm.clone());
        if let Some(ref exe) = id.exe_path {
            if let Some(base) = Path::new(exe).file_name().and_then(|n| n.to_str()) {
                candidate_ids.push(base.to_string());
            }
        }
    }

    for candidate in &candidate_ids {
        if normalized_key(candidate) == normalized_key(HELPER_APP_ID) {
            return Err(app_blocked_error(
                target_pid,
                &resolved_app,
                Some(HELPER_APP_ID),
                "helper",
                None,
            ));
        }
    }

    let Some(list) = blocklist else {
        return Ok(());
    };

    if let Some(client_pid) = list.client_pid {
        match walk_kernel_ancestry(client_pid) {
            Ok(ancestors) => {
                if ancestors.contains(&target_pid) {
                    return Err(app_blocked_error(
                        target_pid,
                        &resolved_app,
                        candidate_ids.first().map(String::as_str),
                        "pid",
                        None,
                    ));
                }
            }
            Err(_) => {
                return Err(app_blocked_error(
                    target_pid,
                    &resolved_app,
                    candidate_ids.first().map(String::as_str),
                    "unknown_ancestry",
                    Some(client_pid),
                ));
            }
        }
    }

    if list.pids.contains(&target_pid) {
        return Err(app_blocked_error(
            target_pid,
            &resolved_app,
            candidate_ids.first().map(String::as_str),
            "pid",
            None,
        ));
    }

    if !list.bundle_ids.is_empty() {
        if candidate_ids.is_empty() {
            return Err(app_blocked_error(
                target_pid,
                &resolved_app,
                None,
                "unknown_owner",
                None,
            ));
        }
        let blocked_keys: HashSet<String> = list
            .bundle_ids
            .iter()
            .map(|entry| normalized_key(entry))
            .collect();
        for candidate in &candidate_ids {
            if blocked_keys.contains(&normalized_key(candidate)) {
                return Err(app_blocked_error(
                    target_pid,
                    &resolved_app,
                    Some(candidate.as_str()),
                    "bundle_id",
                    None,
                ));
            }
        }
    }

    Ok(())
}

fn app_blocked_error(
    pid: i32,
    app_name: &str,
    bundle_id: Option<&str>,
    block_match: &str,
    unknown_ancestry_of: Option<i32>,
) -> BridgeError {
    let mut err = BridgeError::new(
        "app_blocked",
        format!("Target app '{app_name}' (pid {pid}) is blocked ({block_match})."),
    )
    .with_effect_possible(false)
    .with_detail("inputSent", Value::Bool(false))
    .with_detail("blockedPid", Value::from(pid))
    .with_detail("blockedApp", Value::String(app_name.to_string()))
    .with_detail("blockMatch", Value::String(block_match.to_string()));
    if let Some(id) = bundle_id {
        err = err.with_detail("blockedBundleId", Value::String(id.to_string()));
    }
    if let Some(client) = unknown_ancestry_of {
        err = err.with_detail("unknownAncestryOf", Value::from(client));
    }
    err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_with_spaces_and_parens() {
        let stat = "12345 (Web Content (1)) S 4242 12345 12345 0 -1 4194304";
        let parsed = parse_proc_stat_ppid_and_comm(stat).expect("valid stat");
        assert_eq!(parsed.0, "Web Content (1)");
        assert_eq!(parsed.1, 4242);
    }

    #[test]
    fn parses_systemd_scope_and_flatpak_cgroup() {
        let systemd = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-dev.choco\\x2dpi.computer\\x2duse-abcdef123456.scope\n";
        assert_eq!(
            parse_cgroup_app_id(systemd),
            Some((
                "dev.choco-pi.computer-use".to_string(),
                "systemd_scope".to_string()
            ))
        );
        let systemd_named = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-dev.choco\\x2dpi.computer\\x2duse-testcheck.scope\n";
        assert_eq!(
            parse_cgroup_app_id(systemd_named),
            Some((
                "dev.choco-pi.computer-use".to_string(),
                "systemd_scope".to_string()
            ))
        );
        let flatpak = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.keepassxc.KeePassXC-9876.scope\n";
        assert_eq!(
            parse_cgroup_app_id(flatpak),
            Some((
                "org.keepassxc.KeePassXC".to_string(),
                "flatpak_cgroup".to_string()
            ))
        );
    }

    #[test]
    fn ancestry_walk_detects_cycles_and_missing_links() {
        let ok = walk_ancestry_from(70, |pid| match pid {
            70 => Some(60),
            60 => Some(50),
            50 => Some(1),
            _ => None,
        });
        assert_eq!(ok.unwrap(), vec![70, 60, 50]);

        let cycle = walk_ancestry_from(70, |pid| match pid {
            70 => Some(60),
            60 => Some(70),
            _ => None,
        });
        assert!(cycle.is_err());

        let broken = walk_ancestry_from(70, |pid| match pid {
            70 => Some(60),
            _ => None,
        });
        assert!(broken.is_err());
    }

    #[test]
    fn blocks_self_pid_and_helper_app_id() {
        let self_pid = std::process::id() as i32;
        let err = check_target_allowed(self_pid, Some("linux-bridge"), None, None).unwrap_err();
        assert_eq!(err.code, "app_blocked");
        assert_eq!(
            err.details.get("blockMatch").and_then(Value::as_str),
            Some("helper")
        );

        let err2 =
            check_target_allowed(999_999, Some("other"), Some(HELPER_APP_ID), None).unwrap_err();
        assert_eq!(err2.code, "app_blocked");
    }
}
