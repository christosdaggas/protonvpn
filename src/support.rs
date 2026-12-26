use crate::{api::ProtonApi, preferences::Preferences, session::Session};
use anyhow::{Context, Result, ensure};
use gtk::{Box as GtkBox, Button, Entry, Label, Orientation, prelude::*};
use gtk4::{self as gtk, glib};
use std::{path::Path, process::Command};

pub fn report(parent: &gtk::Window, api: ProtonApi, session: Option<Session>, diagnostics: String) {
    let dialog = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .title("Report an issue")
        .default_width(500)
        .build();
    let content = GtkBox::new(Orientation::Vertical, 8);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    dialog.set_child(Some(&content));
    let email = Entry::builder()
        .placeholder_text("Reply email address")
        .input_purpose(gtk::InputPurpose::Email)
        .build();
    let title = Entry::builder().placeholder_text("Summary").build();
    let description = gtk::TextView::builder()
        .height_request(110)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .css_classes(["field"])
        .build();
    let preview = Label::builder()
        .label(&diagnostics)
        .selectable(true)
        .wrap(true)
        .xalign(0.)
        .build();
    let expander = gtk::Expander::builder()
        .label("Review diagnostics")
        .child(&preview)
        .build();
    content.append(&email);
    content.append(&title);
    content.append(
        &Label::builder()
            .label("What happened?")
            .xalign(0.)
            .css_classes(["field-name"])
            .build(),
    );
    content.append(&description);
    let attach = crate::settings_ui::switch(
        &crate::settings_ui::group(&content),
        "Attach the diagnostics shown below",
        "",
        false,
    );
    content.append(&expander);
    let form = gtk::LinkButton::with_label(
        "https://protonvpn.com/support-form",
        "Open the support form in a browser",
    );
    form.set_halign(gtk::Align::Start);
    content.append(&form);
    let message = Label::builder().wrap(true).build();
    content.append(&message);
    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let close = Button::with_label("Close");
    let send = Button::with_label("Send to Proton");
    send.add_css_class("primary");
    actions.append(&close);
    actions.append(&send);
    content.append(&actions);
    close.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));
    let weak = dialog.downgrade();
    send.connect_clicked(move |send| {
        let Some(dialog) = weak.upgrade() else { return };
        let email = email.text().trim().to_owned();
        let title = title.text().trim().to_owned();
        let buffer = description.buffer();
        let description = buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .trim()
            .to_owned();
        if !email.contains('@') || title.is_empty() || description.is_empty() {
            message.set_text("Enter a reply email address, summary and description.");
            return;
        }
        let attachment = attach.is_active().then(|| diagnostics.clone());
        let api = api.clone();
        let session = session.clone();
        let task = crate::runtime().spawn(async move {
            api.report_issue(session.as_ref(), email, title, description, attachment)
                .await
        });
        let send = send.clone();
        let message = message.clone();
        dialog.set_sensitive(false);
        glib::spawn_future_local(async move {
            dialog.set_sensitive(true);
            match crate::joined(task).await {
                Ok(()) => {
                    message.set_text("Report sent to Proton Support.");
                    send.set_sensitive(false);
                }
                Err(e) => message.set_text(&format!("Could not send report: {e}")),
            }
        });
    });
    dialog.present();
}

pub fn notes(parent: &gtk::Window) {
    let w = gtk::Window::builder()
        .title("Release notes")
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(540)
        .default_height(440)
        .build();
    let view = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(16)
        .bottom_margin(16)
        .left_margin(16)
        .right_margin(16)
        .build();
    view.buffer().set_text(concat!(
        "Rust client ",
        env!("CARGO_PKG_VERSION"),
        "\n\nNative GTK4 client: account sign-in, server selection, NetworkManager tunnels, connection settings and tray actions.\n\nOriginal Linux app release history\n\n",
        include_str!("../assets/release_notes.md")
    ));
    w.set_child(Some(&gtk::ScrolledWindow::builder().child(&view).build()));
    w.present();
}

pub fn survey(
    parent: &gtk::Window,
    api: ProtonApi,
    session: Session,
    on_done: impl Fn() + 'static,
) {
    let w = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .title("Proton VPN feedback")
        .default_width(430)
        .build();
    let content = GtkBox::new(Orientation::Vertical, 12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    let question = Label::builder()
        .label("How likely are you to recommend Proton VPN to a friend or colleague?")
        .wrap(true)
        .build();
    let choices: Vec<String> = std::iter::once("Choose a score".into())
        .chain((0..=10).map(|n| n.to_string()))
        .collect();
    let score =
        gtk::DropDown::from_strings(&choices.iter().map(String::as_str).collect::<Vec<_>>());
    let comment = Entry::builder()
        .placeholder_text("Optional feedback")
        .max_length(250)
        .build();
    let error = Label::builder().wrap(true).build();
    content.append(&question);
    content.append(&score);
    content.append(&Label::new(Some("0: very unlikely · 10: very likely")));
    content.append(&comment);
    content.append(&error);
    let actions = GtkBox::new(Orientation::Horizontal, 8);
    content.append(&actions);
    let on_done = std::rc::Rc::new(on_done);
    for (label, send) in [("Dismiss", false), ("Send feedback", true)] {
        let button = Button::with_label(label);
        actions.append(&button);
        let score = score.clone();
        let comment = comment.clone();
        let api = api.clone();
        let session = session.clone();
        let on_done = on_done.clone();
        let w = w.downgrade();
        let error = error.clone();
        button.connect_clicked(move |_| {
            let Some(w) = w.upgrade() else { return };
            if send && score.selected() == 0 {
                error.set_text("Choose a score first.");
                return;
            }
            let response = send.then(|| ((score.selected() - 1) as u8, comment.text().to_string()));
            let api = api.clone();
            let session = session.clone();
            let on_done = on_done.clone();
            let error = error.clone();
            let task = crate::runtime()
                .spawn(async move { api.survey_response(&session, response).await });
            w.set_sensitive(false);
            w.set_deletable(false);
            glib::spawn_future_local(async move {
                match crate::joined(task).await {
                    Ok(()) => {
                        on_done();
                        w.close();
                    }
                    Err(e) => {
                        w.set_sensitive(true);
                        w.set_deletable(true);
                        error.set_text(&e.to_string());
                    }
                }
            });
        });
    }
    w.set_child(Some(&content));
    w.present();
}

pub async fn capture(file: Option<&Path>) -> Result<()> {
    let bus = zbus::Connection::system().await?;
    let proxy = zbus::Proxy::new(
        &bus,
        "org.freedesktop.NetworkManager.protun",
        "/org/freedesktop/NetworkManager/VPN/Plugin",
        "me.proton.vpn.protun",
    )
    .await?;
    use zbus::zvariant::{Fd, Value};
    if let Some(path) = file {
        use std::os::unix::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .context("Choose a new file to save the capture")?;
        let payload = Value::from(((Fd::from(&f), 1u32), 512u64 * 1024 * 1024));
        proxy.call::<_, _, ()>("Run", &((0u32, payload),)).await?;
    } else {
        proxy
            .call::<_, _, ()>("Run", &((1u32, Value::from(0u8)),))
            .await?;
    }
    Ok(())
}

pub fn capture_controls(page: &GtkBox, directory: &Entry) {
    let line = GtkBox::new(Orientation::Horizontal, 8);
    let start = Button::with_label("Start packet capture…");
    let stop = Button::with_label("Stop capture");
    let status = Label::builder().wrap(true).build();
    page.append(&line);
    line.append(&start);
    line.append(&stop);
    page.append(&status);
    stop.set_sensitive(false);
    let capturing = std::rc::Rc::new(std::cell::Cell::new(false));
    line.connect_unrealize({
        let capturing = capturing.clone();
        move |_| {
            if capturing.replace(false) {
                crate::runtime().spawn(async {
                    if let Err(e) = capture(None).await {
                        log::warn!("Failed to stop packet capture: {e}");
                    }
                });
            }
        }
    });
    let run = {
        let line = line.downgrade();
        let start = start.downgrade();
        let stop = stop.downgrade();
        move |file: Option<std::path::PathBuf>| {
            let status = status.clone();
            let line = line.clone();
            let capturing = capturing.clone();
            let (Some(start), Some(stop)) = (start.upgrade(), stop.upgrade()) else {
                return;
            };
            start.set_sensitive(false);
            stop.set_sensitive(false);
            glib::spawn_future_local(async move {
                let enabled = file.is_some();
                let task = crate::runtime().spawn(async move { capture(file.as_deref()).await });
                match crate::joined(task).await {
                    Ok(()) => {
                        capturing.set(enabled);
                        status.set_text(if enabled {
                            "Recording tunnel traffic."
                        } else {
                            "Packet capture stopped."
                        });
                        if enabled && !line.upgrade().is_some_and(|l| l.is_realized()) {
                            let _ = crate::runtime().spawn(capture(None)).await;
                            capturing.set(false);
                        }
                    }
                    Err(e) => status.set_text(&format!("{e:#}")),
                }
                start.set_sensitive(!capturing.get());
                stop.set_sensitive(capturing.get());
            });
        }
    };
    let begin = run.clone();
    let directory = directory.clone();
    start.connect_clicked(move |b| {
        let parent = b.root().and_downcast::<gtk::Window>();
        let choose = gtk::FileDialog::builder()
            .title("Save packet capture")
            .initial_name("proton-vpn.pcap")
            .build();
        if !directory.text().is_empty() {
            choose.set_initial_folder(Some(&gtk::gio::File::for_path(directory.text().as_str())));
        }
        let begin = begin.clone();
        choose.save(
            parent.as_ref(),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                if let Ok(file) = result
                    && let Some(path) = file.path()
                {
                    begin(Some(path));
                }
            },
        );
    });
    stop.connect_clicked(move |_| run(None));
}

/// Only offer a repository change when an official release package is installed.
pub fn release_channel(page: &GtkBox) {
    let button = Button::new();
    let message = Label::builder().wrap(true).build();
    page.append(&button);
    page.append(&message);
    button.set_visible(false);
    glib::spawn_future_local(async move {
        let task = crate::runtime().spawn_blocking(|| {
            if !Path::new("/usr/bin/pkexec").is_file() {
                return None;
            }
            for beta in [true, false] {
                let pkg = if beta {
                    "protonvpn-beta-release"
                } else {
                    "protonvpn-stable-release"
                };
                if Path::new("/usr/bin/dnf").is_file()
                    && Command::new("/usr/bin/rpm")
                        .args(["-q", "--quiet", pkg])
                        .status()
                        .is_ok_and(|s| s.success())
                {
                    return Some((true, beta));
                }
                if Path::new("/usr/bin/apt-get").is_file()
                    && Command::new("/usr/bin/dpkg-query")
                        .args(["-W", "-f=${db:Status-Status}", pkg])
                        .output()
                        .is_ok_and(|o| o.status.success() && o.stdout == b"installed")
                {
                    return Some((false, beta));
                }
            }
            None
        });
        let Some((rpm, beta)) = task.await.ok().flatten() else {
            return;
        };
        let (old, new) = if beta {
            ("protonvpn-beta-release", "protonvpn-stable-release")
        } else {
            ("protonvpn-stable-release", "protonvpn-beta-release")
        };
        button.set_visible(true);
        button.set_label(if beta {
            "Switch Proton packages to stable…"
        } else {
            "Enable beta access for Proton packages…"
        });
        button.connect_clicked(move |b| {
            let parent=b.root().and_downcast::<gtk::Window>();
            let confirm=gtk::AlertDialog::builder().message("Change the system Proton package repository?")
                .detail("This changes the update channel for Proton's own packages installed by your distribution. It does not change how this client is installed or updated.")
                .buttons(["Cancel","Change repository"]).cancel_button(0).default_button(0).build();
            let b=b.clone();let message=message.clone();
            confirm.choose(parent.as_ref(),None::<&gtk::gio::Cancellable>,move |r| {
                if r!=Ok(1) {return;}
                b.set_sensitive(false);
                glib::spawn_future_local(async move {
                    let r=crate::joined(crate::runtime().spawn_blocking(move || -> Result<()> {
                        let args = if rpm {vec!["/usr/bin/dnf","swap","-y",old,new]} else {vec!["/usr/bin/apt-get","install","-y",new]};
                        ensure!(Command::new("/usr/bin/pkexec").args(args).status()?.success(),"Package manager did not change the repository");
                        Ok(())
                    })).await;
                    match r {Ok(())=>message.set_text("Repository changed. Reopen Settings to view the new channel."),Err(e)=>{message.set_text(&e.to_string());b.set_sensitive(true);}}
                });
            });
        });
    });
}

pub fn crash_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        if !Preferences::load().is_ok_and(|s| s.crash_reports) {
            return;
        }
        // Do not include panic text, arguments, stack locals, hostname or user paths.
        // A line number means nothing without its file, so name the file, but
        // never its directory: that can hold the path of the build user's home.
        let (file, line) = info.location().map_or(("unknown", 0), |l| {
            let name = Path::new(l.file()).file_name().and_then(|n| n.to_str());
            (name.unwrap_or("unknown"), l.line())
        });
        let payload = serde_json::json!({"event_id":gtk::glib::uuid_string_random().replace('-',""),
            "level":"fatal","platform":"native","release":concat!("rust-gtk-",env!("CARGO_PKG_VERSION")),
            "message":format!("Rust client panic at {file}:{line}")});
        // A panic can happen inside Tokio. Use an independent bounded transfer.
        let _ = std::thread::spawn(move || {
            if let Ok(rt)=tokio::runtime::Builder::new_current_thread().enable_all().build() {
                rt.block_on(async move {
                    if let Ok(client)=reqwest::Client::builder().timeout(std::time::Duration::from_secs(3)).build() {
                        let _ = client.post("https://vpn-api.proton.me/core/v4/reports/sentry/api/25/store/")
                            .header("X-Sentry-Auth","Sentry sentry_version=7, sentry_key=9a5ea555a4dc48dbbb4cfa72bdbd0899")
                            .json(&payload).send().await;
                    }
                });
            }
        }).join();
    }));
}
