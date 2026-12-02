//! Windows notification-area (system tray) icon and menu. The sync loop runs
//! on a background runtime; this owns the main thread's message loop.

use crate::agent::Agent;
use crate::panel::Panel;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

/// 32×32 icon drawn in code: blue rounded square with three white lines.
fn icon(attention: bool) -> Icon {
    const N: usize = 32;
    let mut px = vec![0u8; N * N * 4];
    let (r, g, b) = if attention {
        (0xd9, 0x7a, 0x1a)
    } else {
        (0x2f, 0x6f, 0xde)
    };
    for y in 0..N {
        for x in 0..N {
            // Rounded corners (radius 7).
            let (cx, cy) = (x.clamp(7, N - 8) as i32, y.clamp(7, N - 8) as i32);
            let (dx, dy) = (x as i32 - cx, y as i32 - cy);
            if dx * dx + dy * dy > 49 {
                continue;
            }
            let line = (y == 10 || y == 11) && (7..23).contains(&x)
                || (y == 15 || y == 16) && (7..19).contains(&x)
                || (y == 20 || y == 21) && (7..15).contains(&x);
            let i = (y * N + x) * 4;
            let (pr, pg, pb) = if line { (255, 255, 255) } else { (r, g, b) };
            px[i..i + 4].copy_from_slice(&[pr, pg, pb, 255]);
        }
    }
    Icon::from_rgba(px, N as u32, N as u32).expect("valid icon")
}

fn status_line(agent: &Agent) -> (String, bool) {
    let st = agent.status.read().unwrap().clone();
    let notice = agent.native.read().unwrap().notice.lock().unwrap().clone();
    if let Some(n) = notice {
        return (n, false);
    }
    let text = if st.server_url.is_none() {
        "Not set up — click to open".to_string()
    } else if !st.signed_in {
        "Signed out".to_string()
    } else if st.paused {
        "Paused".to_string()
    } else if !st.online {
        "Offline — changes saved".to_string()
    } else if st.report.playlists.iter().any(|p| {
        matches!(
            p.status,
            djaysync_sync_engine::PlaylistStatus::WaitingForDjay
        )
    }) {
        "Waiting for djay to close".to_string()
    } else if st.needs_attention {
        "Needs attention".to_string()
    } else {
        format!("Up to date · {} shared", st.report.playlists.len())
    };
    let text = match &st.update_available {
        Some(v) => format!("{text} · update {v} available"),
        None => text,
    };
    (text, st.needs_attention)
}

pub fn run(rt: tokio::runtime::Runtime, agent: Arc<Agent>, panel: Panel) -> anyhow::Result<()> {
    let event_loop = EventLoopBuilder::new().build();

    let status_item = MenuItem::new("djaySync", false, None);
    let open = MenuItem::new("Open djaySync", true, None);
    let sync = MenuItem::new("Sync now", true, None);
    let join = MenuItem::new("Join a shared playlist…", true, None);
    let pause = CheckMenuItem::new(
        "Pause syncing",
        true,
        agent.settings.read().unwrap().paused,
        None,
    );
    let login = CheckMenuItem::new(
        "Start when I sign in",
        true,
        crate::platform_ui::autostart_enabled(),
        None,
    );
    let updates = MenuItem::new("Check for updates…", true, None);
    let quit = MenuItem::new("Quit djaySync", true, None);
    let menu = Menu::new();
    menu.append_items(&[
        &status_item,
        &PredefinedMenuItem::separator(),
        &open,
        &sync,
        &join,
        &PredefinedMenuItem::separator(),
        &pause,
        &login,
        &updates,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    let menu_rx = MenuEvent::receiver();
    let tray_rx = TrayIconEvent::receiver();
    let mut tray = None;
    let mut last_attention = false;
    let handle = rt.handle().clone();

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(1500));
        if let Event::NewEvents(StartCause::Init) = event {
            tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu.clone()))
                .with_menu_on_left_click(false)
                .with_tooltip("djaySync")
                .with_icon(icon(false))
                .build()
                .ok();
            // First run: show the setup page.
            if agent.settings.read().unwrap().server_url.is_none() {
                crate::platform_ui::open_url(&panel.url("settings"));
            }
        }

        while let Ok(ev) = tray_rx.try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                crate::platform_ui::open_url(&panel.url("playlists"));
            }
        }

        while let Ok(ev) = menu_rx.try_recv() {
            let id = ev.id;
            if id == *open.id() {
                crate::platform_ui::open_url(&panel.url("playlists"));
            } else if id == *join.id() {
                crate::platform_ui::open_url(&panel.url("join"));
            } else if id == *updates.id() {
                crate::platform_ui::open_url(&panel.url("settings"));
            } else if id == *sync.id() {
                agent.trigger.notify_one();
            } else if id == *pause.id() {
                let on = pause.is_checked();
                let a = agent.clone();
                handle.spawn(async move {
                    let _ = a
                        .handle("set_paused", serde_json::json!({ "paused": on }))
                        .await;
                });
            } else if id == *login.id() {
                if let Err(e) = crate::platform_ui::set_autostart(login.is_checked()) {
                    tracing::warn!(error = %e, "autostart");
                    login.set_checked(crate::platform_ui::autostart_enabled());
                }
            } else if id == *quit.id() {
                agent.shutdown.notify_waiters();
                tray.take();
                std::thread::sleep(Duration::from_millis(300));
                std::process::exit(0);
            }
        }

        let (text, attention) = status_line(&agent);
        status_item.set_text(&text);
        if let Some(t) = &tray {
            let _ = t.set_tooltip(Some(format!("djaySync — {text}")));
            if attention != last_attention {
                let _ = t.set_icon(Some(icon(attention)));
                last_attention = attention;
            }
        }
    });
}
