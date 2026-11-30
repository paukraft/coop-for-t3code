//! The shell: the tray icon and the popover panel it toggles. Where there is no tray (Linux
//! desktops without a StatusNotifier host), the panel is an ordinary window instead. While a
//! session is live the tray says so (tooltip) and its menu can stop it; the tooltip also says
//! how many people ask to join.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use coop_core::{Node, NodeEvent};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, PhysicalPosition, Runtime, WebviewWindow, WindowEvent};
use tokio::sync::broadcast::error::RecvError;

use crate::backend::Backend;

/// The panel window's label, as in tauri.conf.json.
const PANEL: &str = "panel";
const TRAY: &str = "main";
const NAME: &str = "Co-op for T3 Code";
/// Menu item ids; a live session's Stop item is [`STOP`] followed by its id.
const OPEN: &str = "open";
const QUIT: &str = "quit";
const STOP: &str = "stop:";
/// macOS tints the black template icon to its menu bar; other trays show it as is, and their
/// panels are often dark, so they get the app icon.
const TRAY_ICON: &[u8] = if cfg!(target_os = "macos") {
    include_bytes!("../icons/tray@2x.png")
} else {
    include_bytes!("../icons/64x64.png")
};

/// A tray click this soon after the panel lost focus is the click that took it: it closes the
/// panel (already hidden) rather than opening it again. Windows reports the focus loss first.
const CLICK_AFTER_BLUR: Duration = Duration::from_millis(300);

#[derive(Default)]
pub struct Shell {
    /// No tray to open the panel from, so it is an ordinary window: see `follow_tray_host`.
    windowed: AtomicBool,
    /// When losing focus last hid the panel.
    blurred_at: Mutex<Option<Instant>>,
}

pub fn setup(handle: &AppHandle) -> tauri::Result<()> {
    TrayIconBuilder::with_id(TRAY)
        .icon(tauri::image::Image::from_bytes(TRAY_ICON)?)
        .icon_as_template(true)
        .tooltip(NAME)
        .menu(&menu(handle, &[])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|handle, event| match event.id.as_ref() {
            OPEN => toggle_panel(handle, None),
            QUIT => handle.exit(0),
            id => {
                if let Some(session) = id.strip_prefix(STOP) {
                    stop_session(handle, session.to_owned());
                }
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                position,
                ..
            } = event
            {
                toggle_panel(
                    tray.app_handle(),
                    Some(Anchor {
                        icon: rect,
                        cursor: position,
                    }),
                );
            }
        })
        .build(handle)?;

    if let Some(panel) = handle.get_webview_window(PANEL) {
        #[cfg(target_os = "macos")]
        round_corners(&panel);
        let window = panel.clone();
        let handle = handle.clone();
        panel.on_window_event(move |e| match e {
            WindowEvent::Focused(false) if !windowed(&handle) => {
                *shell(&handle)
                    .blurred_at
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
                hide(&handle, &window);
            }
            // The panel lives as long as the app: a close (Alt+F4, Cmd+W) only hides it. As a
            // window it is minimized instead, as it may have no tray to come back from.
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                if windowed(&handle) {
                    let _ = window.minimize();
                } else {
                    hide(&handle, &window);
                }
            }
            _ => {}
        });
    }
    #[cfg(target_os = "linux")]
    follow_tray_host(handle);
    Ok(())
}

/// Open, a Stop item for each live session (id, name), and Quit.
fn menu<R: Runtime>(handle: &AppHandle<R>, live: &[(String, String)]) -> tauri::Result<Menu<R>> {
    let menu = Menu::new(handle)?;
    menu.append(&MenuItem::with_id(
        handle,
        OPEN,
        "Open Co-op",
        true,
        None::<&str>,
    )?)?;
    if !live.is_empty() {
        menu.append(&PredefinedMenuItem::separator(handle)?)?;
        for (id, name) in live {
            let stop = format!("Stop {name}");
            menu.append(&MenuItem::with_id(
                handle,
                format!("{STOP}{id}"),
                stop,
                true,
                None::<&str>,
            )?)?;
        }
        menu.append(&PredefinedMenuItem::separator(handle)?)?;
    }
    menu.append(&MenuItem::with_id(
        handle,
        QUIT,
        "Quit Co-op",
        true,
        None::<&str>,
    )?)?;
    Ok(menu)
}

fn tooltip(live: &[(String, String)], asking: usize) -> String {
    let live = match live {
        [] => NAME.to_owned(),
        [(_, name)] => format!("{NAME} · {name} is live"),
        _ => format!("{NAME} · {} sessions live", live.len()),
    };
    match asking {
        0 => live,
        1 => format!("{live} · 1 asks to join"),
        _ => format!("{live} · {asking} ask to join"),
    }
}

/// Keeps the tray's tooltip and menu in step with the live sessions, in the node's order, and
/// the tooltip with how many ask to join, while the node runs.
pub async fn follow_sessions<R: Runtime>(app: AppHandle<R>, node: Node) {
    let mut events = node.events();
    let mut shown = (Vec::new(), 0);
    loop {
        let live: Vec<(String, String)> = node
            .sessions()
            .into_iter()
            .filter(|session| session.live_since.is_some())
            .map(|session| (session.id, session.name))
            .collect();
        let now = (live, node.knocks().len());
        if now != shown
            && let Some(tray) = app.tray_by_id(TRAY)
        {
            let (live, asking) = &now;
            let updated = menu(&app, live).and_then(|menu| {
                tray.set_menu(Some(menu))?;
                tray.set_tooltip(Some(tooltip(live, *asking)))
            });
            match updated {
                Ok(()) => shown = now,
                Err(error) => tracing::warn!("updating the tray: {error}"),
            }
        }
        loop {
            match events.recv().await {
                Ok(NodeEvent::State | NodeEvent::Knocks) | Err(RecvError::Lagged(_)) => break,
                Ok(_) => {}
                Err(RecvError::Closed) => return,
            }
        }
    }
}

fn stop_session(handle: &AppHandle, id: String) {
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        let stopped = match handle.state::<Backend>().node(&handle).await {
            Ok(node) => node.stop_session(&id).map_err(|error| format!("{error:#}")),
            Err(error) => Err(error),
        };
        if let Err(error) = stopped {
            tracing::warn!("stopping a session from the tray: {error}");
        }
    });
}

/// Rounds the panel like the cards inside it; a borderless macOS window is square. The corners
/// are cut from the content view, so the window shadow follows them.
#[cfg(target_os = "macos")]
fn round_corners(panel: &WebviewWindow) {
    use objc2_app_kit::{NSColor, NSWindow};
    use objc2_quartz_core::kCACornerCurveContinuous;
    const RADIUS: f64 = 18.0;
    let Ok(ns_window) = panel.ns_window() else {
        return;
    };
    // SAFETY: Tauri hands out the panel's live NSWindow, and setup runs on the main thread.
    let window = unsafe { &*ns_window.cast::<NSWindow>() };
    let Some(view) = window.contentView() else {
        return;
    };
    view.setWantsLayer(true);
    let Some(layer) = view.layer() else {
        return;
    };
    layer.setCornerRadius(RADIUS);
    // SAFETY: a constant AppKit exports.
    layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
    layer.setMasksToBounds(true);
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.invalidateShadow();
}

/// The clicked tray icon: its rect, and the cursor that says which screen it is on (each screen
/// has its own menu bar).
pub struct Anchor {
    icon: tauri::Rect,
    cursor: PhysicalPosition<f64>,
}

fn toggle_panel(handle: &AppHandle, anchor: Option<Anchor>) {
    let Some(panel) = handle.get_webview_window(PANEL) else {
        return;
    };
    let just_blurred = shell(handle)
        .blurred_at
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .is_some_and(|at| at.elapsed() < CLICK_AFTER_BLUR);
    if panel.is_visible().unwrap_or(false) {
        hide(handle, &panel);
    } else if !just_blurred {
        open_panel(handle, anchor);
    }
}

fn shell(handle: &AppHandle) -> tauri::State<'_, Shell> {
    handle.state::<Shell>()
}

fn windowed(handle: &AppHandle) -> bool {
    shell(handle).windowed.load(Ordering::Relaxed)
}

fn hide(handle: &AppHandle, panel: &WebviewWindow) {
    let _ = panel.hide();
    handle.state::<Backend>().set_panel_visible(handle, false);
}

/// Shows the panel: under the tray icon, or as it was left when it is a window.
pub fn open_panel(handle: &AppHandle, anchor: Option<Anchor>) {
    let Some(panel) = handle.get_webview_window(PANEL) else {
        return;
    };
    if !windowed(handle) {
        place_under_tray(handle, &panel, anchor);
    }
    show_focused(&panel);
    handle.state::<Backend>().set_panel_visible(handle, true);
}

fn place_under_tray(handle: &AppHandle, panel: &WebviewWindow, anchor: Option<Anchor>) {
    let anchor = anchor.or_else(|| {
        let cursor = handle.cursor_position().ok()?;
        // Linux trays don't say where their icon is; there the panel opens from the tray menu,
        // so the cursor that just picked "Open" stands in for the icon.
        let icon = handle
            .tray_by_id(TRAY)?
            .rect()
            .ok()
            .flatten()
            .unwrap_or(tauri::Rect {
                position: cursor.into(),
                size: tauri::PhysicalSize::new(0, 0).into(),
            });
        Some(Anchor { icon, cursor })
    });
    if let Some(at) = anchor.and_then(|a| panel_position(handle, panel, &a)) {
        let _ = panel.set_position(at);
    }
}

/// Follows whether a tray can show the icon. Linux desktops may have none (GNOME without the
/// AppIndicator extension): there the panel becomes an ordinary window, shown at once, minimized
/// rather than hidden on close, and also brought back by launching the app again. Trays find icons through the StatusNotifierWatcher on
/// the session bus, so its owner coming and going switches modes, also when the tray starts
/// after the app at login.
#[cfg(target_os = "linux")]
fn follow_tray_host(handle: &AppHandle) {
    use gtk::gio;
    let (appeared, vanished) = (handle.clone(), handle.clone());
    gio::bus_watch_name(
        gio::BusType::Session,
        "org.kde.StatusNotifierWatcher",
        gio::BusNameWatcherFlags::NONE,
        move |_, _, _| set_windowed(&appeared, false),
        move |_, _| set_windowed(&vanished, true),
    );
}

#[cfg(target_os = "linux")]
fn set_windowed(handle: &AppHandle, windowed: bool) {
    if shell(handle).windowed.swap(windowed, Ordering::Relaxed) == windowed {
        return;
    }
    let Some(panel) = handle.get_webview_window(PANEL) else {
        return;
    };
    let _ = panel.set_decorations(windowed);
    let _ = panel.set_skip_taskbar(!windowed);
    let _ = panel.set_always_on_top(!windowed);
    if windowed {
        // GTK centers it as it maps; the window is not mapped yet, so its size reads zero here.
        if let Ok(window) = panel.gtk_window() {
            gtk::prelude::GtkWindowExt::set_position(&window, gtk::WindowPosition::Center);
        }
        open_panel(handle, None);
    } else {
        hide(handle, &panel);
    }
}

/// Shows the panel with focus, so clicking elsewhere hides it.
fn show_focused(panel: &WebviewWindow) {
    let _ = panel.show();
    #[cfg(target_os = "linux")]
    {
        // `set_focus` is dropped while the queued show is pending, so GTK presents it here.
        let panel = panel.clone();
        let _ = panel.clone().run_on_main_thread(move || {
            if let Ok(window) = panel.gtk_window() {
                present(&window);
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = panel.set_focus();
}

/// Shows and focuses a window as of now. The click reached us through the tray host, so GTK has
/// no event time of ours: stamped "current time", window managers take it for focus stealing
/// and refuse. On X11 the server's clock gives a real time; Wayland has no such check here.
#[cfg(target_os = "linux")]
fn present(window: &gtk::ApplicationWindow) {
    use gtk::prelude::*;
    window.realize();
    match window
        .window()
        .and_then(|w| w.downcast::<gdkx11::X11Window>().ok())
    {
        Some(w) => window.present_with_time(gdkx11::functions::x11_get_server_time(&w)),
        None => window.present(),
    }
}

/// A dropdown card under the tray icon (above it for a bottom taskbar), kept on its screen.
///
/// macOS reports the icon in points times its own screen's scale and each monitor in points
/// times its scale, so with mixed scales those "physical" ranges overlap: there everything is
/// worked out in points. Elsewhere physical coordinates are one consistent space.
fn panel_position(
    handle: &AppHandle,
    panel: &WebviewWindow,
    a: &Anchor,
) -> Option<tauri::Position> {
    const GAP: f64 = 6.0;
    let monitors = handle.available_monitors().ok()?;
    let unit = |m: &tauri::Monitor| {
        if cfg!(target_os = "macos") {
            m.scale_factor()
        } else {
            1.0
        }
    };
    let icon_in = |m: &tauri::Monitor| {
        let at = a.icon.position.to_physical::<f64>(m.scale_factor());
        let size = a.icon.size.to_physical::<f64>(m.scale_factor());
        let u = unit(m);
        (at.x / u, at.y / u, size.width / u, size.height / u)
    };
    let bounds = |m: &tauri::Monitor| {
        let u = unit(m);
        let (p, s) = (m.position(), m.size());
        (
            f64::from(p.x) / u,
            f64::from(p.y) / u,
            f64::from(s.width) / u,
            f64::from(s.height) / u,
        )
    };
    let contains = |m: &tauri::Monitor| {
        let (x, y, ..) = icon_in(m);
        let (mx, my, mw, mh) = bounds(m);
        x >= mx && x < mx + mw && y >= my && y < my + mh
    };
    let monitor = if cfg!(target_os = "macos") {
        // Of the screens that could hold it, the one where the icon is menu-bar tall.
        const MENU_BAR_PT: f64 = 24.0;
        monitors.iter().filter(|m| contains(m)).min_by(|x, y| {
            let off = |m: &tauri::Monitor| (icon_in(m).3 / MENU_BAR_PT).ln().abs();
            off(x).total_cmp(&off(y))
        })
    } else {
        monitors.iter().find(|m| {
            let (mx, my, mw, mh) = bounds(m);
            a.cursor.x >= mx && a.cursor.x < mx + mw && a.cursor.y >= my && a.cursor.y < my + mh
        })
    }?;
    let (ix, iy, iw, ih) = icon_in(monitor);
    let (mx, my, mw, mh) = bounds(monitor);
    let logical = panel
        .outer_size()
        .ok()?
        .to_logical::<f64>(panel.scale_factor().ok()?);
    let (w, h) = if cfg!(target_os = "macos") {
        (logical.width, logical.height)
    } else {
        (
            logical.width * monitor.scale_factor(),
            logical.height * monitor.scale_factor(),
        )
    };
    let gap = GAP
        * if cfg!(target_os = "macos") {
            1.0
        } else {
            monitor.scale_factor()
        };
    let x = (ix + iw / 2.0 - w / 2.0).clamp(mx + gap, (mx + mw - w - gap).max(mx + gap));
    let y = if iy < my + mh / 2.0 {
        iy + ih + gap
    } else {
        iy - h - gap
    };
    Some(if cfg!(target_os = "macos") {
        tauri::Position::Logical(tauri::LogicalPosition::new(x, y))
    } else {
        tauri::Position::Physical(tauri::PhysicalPosition::new(
            x.round() as i32,
            y.round() as i32,
        ))
    })
}
