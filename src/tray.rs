//! StatusNotifierItem with a DBusMenu rendered at the icon by the panel.
use async_channel::Sender;
use ksni::TrayMethods;
use tokio::sync::watch;

#[derive(Clone)]
pub enum TrayCommand {
    Availability(bool),
    Connect(String),
    Stop,
    Settings,
    Hide,
    Open,
    Browse,
    Refresh,
    SignOut,
    Quit,
}

struct Tray {
    tx: Sender<TrayCommand>,
    state: TrayState,
}

#[derive(Clone, Default)]
pub struct TrayState {
    pub signed_in: bool,
    pub pins: Vec<String>,
    pub recents: Vec<String>,
    pub status: Option<String>,
    pub connected: bool,
    pub failed: bool,
}

impl Tray {
    fn action(&self, label: &str, action: TrayCommand) -> ksni::MenuItem<Self> {
        ksni::menu::StandardItem {
            label: label.into(),
            activate: Box::new(move |tray: &mut Self| {
                let _ = tray.tx.try_send(action.clone());
            }),
            ..Default::default()
        }
        .into()
    }
}

impl ksni::Tray for Tray {
    const MENU_ON_ACTIVATE: bool = true;

    fn watcher_online(&self) {
        let _ = self.tx.try_send(TrayCommand::Availability(true));
    }

    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        let _ = self.tx.try_send(TrayCommand::Availability(false));
        true
    }

    fn id(&self) -> String {
        crate::APP_ID.into()
    }
    fn title(&self) -> String {
        "Proton VPN".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // The bundled Proton logo's triangle rasterized without its square tile.
        // Leave IconName empty so the panel cannot substitute a themed app icon.
        let mut data = include_bytes!("../assets/proton-icon-32.argb").to_vec();
        if !self.state.connected {
            for [_, red, green, blue] in data.as_chunks_mut::<4>().0 {
                let gray = ((54 * u16::from(*red)
                    + 183 * u16::from(*green)
                    + 19 * u16::from(*blue))
                    / 256) as u8;
                (*red, *green, *blue) = (gray, gray, gray);
            }
        }
        vec![ksni::Icon {
            width: 32,
            height: 32,
            data,
        }]
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        let desc = if self.state.connected {
            "Connected"
        } else if self.state.failed {
            "Connection failed"
        } else if self.state.status.is_some() {
            "Connecting"
        } else {
            "Disconnected"
        };
        ksni::ToolTip {
            title: "Proton VPN".into(),
            description: desc.into(),
            ..Default::default()
        }
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let mut menu = vec![self.action("Open Proton VPN", TrayCommand::Open)];
        if self.state.signed_in {
            if let Some(status) = &self.state.status {
                menu.push(self.action(status, TrayCommand::Stop));
            } else {
                menu.push(self.action("Quick connect", TrayCommand::Connect("FASTEST".into())));
                for pin in &self.state.pins {
                    menu.push(self.action(
                        &format!("Connect to {pin}"),
                        TrayCommand::Connect(pin.clone()),
                    ));
                }
                for recent in &self.state.recents {
                    if !self.state.pins.contains(recent) {
                        menu.push(self.action(
                            &format!("Recent: {recent}"),
                            TrayCommand::Connect(recent.clone()),
                        ));
                    }
                }
            }
            menu.extend([
                self.action("Choose a server", TrayCommand::Browse),
                self.action("Settings…", TrayCommand::Settings),
                self.action("Hide window", TrayCommand::Hide),
                self.action("Refresh servers", TrayCommand::Refresh),
                ksni::MenuItem::Separator,
                self.action("Sign out", TrayCommand::SignOut),
            ]);
        }
        menu.push(self.action("Quit", TrayCommand::Quit));
        menu
    }
}

pub fn spawn(tx: Sender<TrayCommand>, mut state: watch::Receiver<TrayState>) {
    crate::runtime().spawn(async move {
        let tray = Tray {
            tx: tx.clone(),
            state: state.borrow_and_update().clone(),
        };
        match tray.spawn().await {
            Ok(handle) => {
                let _ = tx.try_send(TrayCommand::Availability(true));
                while state.changed().await.is_ok() {
                    let active = state.borrow_and_update().clone();
                    if handle
                        .update(move |tray| tray.state = active)
                        .await
                        .is_none()
                    {
                        let _ = tx.try_send(TrayCommand::Availability(false));
                        break;
                    }
                }
            }
            Err(error) => {
                log::warn!("Tray unavailable: {error}");
                let _ = tx.try_send(TrayCommand::Availability(false));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray as _;

    #[test]
    fn tray_uses_the_transparent_triangle_with_color_only_when_connected() {
        let (tx, _) = async_channel::unbounded();
        let mut tray = Tray {
            tx,
            state: TrayState::default(),
        };
        tray.state.connected = true;
        let reference = tray.icon_pixmap().remove(0);
        assert_eq!((reference.width, reference.height), (32, 32));
        assert_eq!(reference.data.len(), 32 * 32 * 4);
        let alpha = |x: usize, y: usize| reference.data[(y * 32 + x) * 4];
        for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31), (4, 16), (27, 24)] {
            assert_eq!(alpha(x, y), 0);
        }
        assert_eq!(alpha(16, 14), 255);

        for (connected, failed, status) in [
            (false, false, None),
            (false, false, Some("Connecting")),
            (true, false, Some("Disconnect")),
            (false, true, None),
        ] {
            tray.state.connected = connected;
            tray.state.failed = failed;
            tray.state.status = status.map(str::to_owned);
            assert!(tray.icon_name().is_empty());
            let icon = tray.icon_pixmap().remove(0);
            if connected {
                assert_eq!(icon.data, reference.data);
            } else {
                assert_ne!(icon.data, reference.data);
                for (pixel, original) in icon
                    .data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(reference.data.as_chunks::<4>().0)
                {
                    assert_eq!(pixel[0], original[0]);
                    assert_eq!(pixel[1], pixel[2]);
                    assert_eq!(pixel[2], pixel[3]);
                }
            }
        }
    }
}
