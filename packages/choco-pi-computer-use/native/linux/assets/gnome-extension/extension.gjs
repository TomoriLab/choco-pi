import { Extension } from "resource:///org/gnome/shell/extensions/extension.js";
import * as Main from "resource:///org/gnome/shell/ui/main.js";
import * as PanelMenu from "resource:///org/gnome/shell/ui/panelMenu.js";
import Clutter from "gi://Clutter";
import Gio from "gi://Gio";
import GLib from "gi://GLib";
import Meta from "gi://Meta";
import St from "gi://St";

const DBUS_PATH = "/dev/choco_pi/ComputerUse";
const PROTOCOL_VERSION = 1;

const DBUS_XML = `
<node>
  <interface name="dev.choco_pi.ComputerUse1">
    <method name="Ping">
      <arg type="u" direction="out" name="protocolVersion" />
      <arg type="s" direction="out" name="shellVersion" />
    </method>
    <method name="ListWindows">
      <arg type="s" direction="out" name="windowsJson" />
    </method>
    <method name="GetFocusedWindow">
      <arg type="s" direction="out" name="windowJson" />
    </method>
    <method name="FocusWindow">
      <arg type="u" direction="in" name="windowId" />
      <arg type="b" direction="in" name="allowWorkspaceSwitch" />
      <arg type="b" direction="out" name="ok" />
      <arg type="s" direction="out" name="reason" />
    </method>
    <method name="RestoreUserFocus">
      <arg type="u" direction="in" name="windowId" />
      <arg type="u" direction="in" name="expectedFrontmostPid" />
      <arg type="b" direction="out" name="appRestored" />
      <arg type="b" direction="out" name="windowRestored" />
      <arg type="s" direction="out" name="reason" />
    </method>
    <method name="SetWindowFrame">
      <arg type="u" direction="in" name="windowId" />
      <arg type="i" direction="in" name="x" />
      <arg type="i" direction="in" name="y" />
      <arg type="i" direction="in" name="w" />
      <arg type="i" direction="in" name="h" />
      <arg type="b" direction="out" name="ok" />
    </method>
    <method name="SetActivityIndicator">
      <arg type="b" direction="in" name="active" />
      <arg type="s" direction="in" name="label" />
      <arg type="b" direction="out" name="ok" />
    </method>
    <signal name="AbortRequested" />
  </interface>
</node>`;

function safeMonitorIndex(metaWindow) {
  const monitor = metaWindow.get_monitor();
  const count = global.display.get_n_monitors();
  if (monitor < 0 || monitor >= count) return 0;
  return monitor;
}

function safeScaleFactor(monitorIndex) {
  try {
    const scale = global.display.get_monitor_scale(monitorIndex);
    return Number.isFinite(scale) && scale > 0 ? scale : 1;
  } catch {
    return 1;
  }
}

function serializeWindow(metaWindow, zOrder, activeWorkspaceIndex) {
  const rect = metaWindow.get_frame_rect();
  const monitor = safeMonitorIndex(metaWindow);
  const workspace = metaWindow.get_workspace();
  const workspaceIndex = workspace ? workspace.index() : -1;
  const onAll = metaWindow.is_on_all_workspaces();
  const onActive = onAll || workspaceIndex === activeWorkspaceIndex;
  const windowType = metaWindow.get_window_type();
  const isModal =
    metaWindow.is_attached_dialog() ||
    windowType === Meta.WindowType.DIALOG ||
    windowType === Meta.WindowType.MODAL_DIALOG;
  return {
    windowId: metaWindow.get_id(),
    pid: metaWindow.get_pid(),
    title: metaWindow.get_title() ?? "",
    wmClass: metaWindow.get_wm_class() ?? "",
    gtkApplicationId: metaWindow.get_gtk_application_id() ?? "",
    framePoints: { x: rect.x, y: rect.y, w: rect.width, h: rect.height },
    scaleFactor: safeScaleFactor(monitor),
    zOrder,
    isFocused: metaWindow.has_focus(),
    isMinimized: metaWindow.minimized,
    isModal,
    isOnscreen: !metaWindow.minimized && onActive,
    offSpace: !metaWindow.minimized && !onActive,
    workspaceIndex,
    monitor,
    layer: metaWindow.get_layer(),
  };
}

function findWindowById(windowId) {
  const actors = global.get_window_actors();
  for (let i = actors.length - 1; i >= 0; i -= 1) {
    const metaWindow = actors[i]?.meta_window;
    if (metaWindow && metaWindow.get_id() === windowId) return metaWindow;
  }
  return null;
}

export default class ChocoPiComputerUseExtension extends Extension {
  enable() {
    this._indicator = null;
    this._indicatorLabel = null;
    this._dbus = Gio.DBusExportedObject.wrapJSObject(DBUS_XML, this);
    this._dbus.export(Gio.DBus.session, DBUS_PATH);
  }

  disable() {
    this._destroyIndicator();
    if (this._dbus) {
      this._dbus.flush();
      this._dbus.unexport();
      this._dbus = null;
    }
  }

  _destroyIndicator() {
    if (this._indicator) {
      this._indicator.destroy();
      this._indicator = null;
      this._indicatorLabel = null;
    }
  }

  _ensureIndicator(labelText) {
    if (!this._indicator) {
      this._indicator = new PanelMenu.Button(0.0, "choco-pi computer-use", false);
      this._indicatorLabel = new St.Label({
        text: labelText,
        y_align: Clutter.ActorAlign.CENTER,
      });
      this._indicator.add_child(this._indicatorLabel);
      this._indicator.connect("button-press-event", () => {
        if (this._dbus) this._dbus.emit_signal("AbortRequested", null);
        return Clutter.EVENT_STOP;
      });
      Main.panel.addToStatusArea("choco-pi-computer-use", this._indicator, 1, "right");
      return;
    }
    if (this._indicatorLabel) this._indicatorLabel.set_text(labelText);
  }

  Ping() {
    const shellVersion = GLib.getenv("GNOME_SHELL_VERSION") ?? "unknown";
    return [PROTOCOL_VERSION, shellVersion];
  }

  ListWindows() {
    const activeWorkspace = global.workspace_manager.get_active_workspace_index();
    const actors = global.get_window_actors();
    const windows = [];
    for (let i = actors.length - 1; i >= 0; i -= 1) {
      const metaWindow = actors[i]?.meta_window;
      if (!metaWindow || metaWindow.is_skip_taskbar()) continue;
      windows.push(serializeWindow(metaWindow, windows.length, activeWorkspace));
    }
    return JSON.stringify(windows);
  }

  GetFocusedWindow() {
    const focused = global.display.get_focus_window();
    if (!focused) return JSON.stringify(null);
    const activeWorkspace = global.workspace_manager.get_active_workspace_index();
    return JSON.stringify(serializeWindow(focused, 0, activeWorkspace));
  }

  FocusWindow(windowId, allowWorkspaceSwitch) {
    const metaWindow = findWindowById(windowId);
    if (!metaWindow) return [false, "window_not_found"];
    const activeWorkspace = global.workspace_manager.get_active_workspace_index();
    const workspace = metaWindow.get_workspace();
    const onActive =
      metaWindow.is_on_all_workspaces() || (workspace && workspace.index() === activeWorkspace);
    if (!onActive && !allowWorkspaceSwitch) return [false, "off_space_foreground"];
    if (!onActive && workspace) workspace.activate(global.get_current_time());
    if (metaWindow.minimized) metaWindow.unminimize();
    metaWindow.activate(global.get_current_time());
    return [true, "ok"];
  }

  RestoreUserFocus(windowId, expectedFrontmostPid) {
    const current = global.display.get_focus_window();
    if (expectedFrontmostPid > 0 && current && current.get_pid() !== expectedFrontmostPid) {
      return [false, false, "frontmost_changed"];
    }
    const target = findWindowById(windowId);
    if (!target) return [false, false, "window_not_found"];
    const activeWorkspace = global.workspace_manager.get_active_workspace_index();
    const workspace = target.get_workspace();
    const onActive =
      target.is_on_all_workspaces() || (workspace && workspace.index() === activeWorkspace);
    if (!onActive) return [false, false, "off_space_foreground"];
    if (target.minimized) target.unminimize();
    target.activate(global.get_current_time());
    const after = global.display.get_focus_window();
    const windowRestored = Boolean(after && after.get_id() === target.get_id());
    const appRestored = Boolean(after && after.get_pid() === target.get_pid());
    return [appRestored, windowRestored, windowRestored ? "restored" : "app_restored"];
  }

  SetWindowFrame(windowId, x, y, w, h) {
    const metaWindow = findWindowById(windowId);
    if (!metaWindow) return false;
    metaWindow.move_resize_frame(true, x, y, Math.max(1, w), Math.max(1, h));
    return true;
  }

  SetActivityIndicator(active, label) {
    if (!active) {
      this._destroyIndicator();
      return true;
    }
    this._ensureIndicator(label || "choco-pi active (click to stop)");
    return true;
  }
}
