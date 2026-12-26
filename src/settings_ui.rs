use crate::{api::ProtonApi, preferences::*, services, session::Session};
use anyhow::{Context, Result, ensure};
use gtk::{Box as GtkBox, Button, DropDown, Entry, Label, Orientation, Switch, prelude::*};
use gtk4::{self as gtk, glib};
use std::{net::IpAddr, path::Path};

fn row(group: &GtkBox, title: &str, hint: &str, control: &impl IsA<gtk::Widget>) {
    let line = GtkBox::new(Orientation::Horizontal, 20);
    line.add_css_class("setting-row");
    let text = GtkBox::new(Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let label = Label::builder()
        .label(title)
        .wrap(true)
        .xalign(0.)
        .mnemonic_widget(control)
        .css_classes(["setting-name"])
        .build();
    text.append(&label);
    if !hint.is_empty() {
        let hint = Label::builder()
            .label(hint)
            .wrap(true)
            .xalign(0.)
            .css_classes(["setting-hint"])
            .build();
        if control.is::<Entry>() {
            // Break beside a field without leaving one word on the last line.
            hint.set_halign(gtk::Align::Start);
            hint.set_max_width_chars(34);
        }
        text.append(&hint);
    }
    line.append(&text);
    let control = control.as_ref();
    control.update_property(&[gtk::accessible::Property::Label(title)]);
    control.set_valign(gtk::Align::Center);
    line.append(control);
    group.append(&line);
}

/// A card of related settings.
pub(crate) fn group(page: &GtkBox) -> GtkBox {
    let group = GtkBox::new(Orientation::Vertical, 0);
    group.add_css_class("settings-group");
    page.append(&group);
    group
}

pub(crate) fn switch(group: &GtkBox, name: &str, hint: &str, value: bool) -> Switch {
    let control = Switch::builder().active(value).build();
    row(group, name, hint, &control);
    control
}

fn entry(group: &GtkBox, name: &str, hint: &str, text: &str) -> Entry {
    let control = Entry::builder().text(text).width_request(210).build();
    row(group, name, hint, &control);
    control
}

fn choice(group: &GtkBox, name: &str, hint: &str, labels: &[&str], selected: usize) -> DropDown {
    let control = DropDown::from_strings(labels);
    control.set_selected(selected as u32);
    control.set_width_request(150);
    row(group, name, hint, &control);
    control
}

fn page(book: &gtk::Stack, title: &str) -> GtkBox {
    let page = GtkBox::new(Orientation::Vertical, 16);
    page.set_margin_start(24);
    page.set_margin_end(24);
    page.set_margin_top(4);
    page.set_margin_bottom(24);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&page)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    book.add_titled(&scroll, Some(title), title);
    page
}

fn parts(text: &Entry) -> Vec<String> {
    text.text()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// What the Settings window shows and edits.
pub struct SettingsInput {
    pub prefs: Preferences,
    pub session: Session,
    pub api: ProtonApi,
    pub flags: std::collections::HashSet<String>,
    /// A tunnel is up: the protocol and kill switch cannot change.
    pub connected: bool,
}

pub fn open(
    parent: &gtk::Window,
    input: SettingsInput,
    on_tier: impl Fn(i64) + 'static,
    on_save: impl Fn(Preferences) + 'static,
) -> gtk::Window {
    let SettingsInput {
        prefs,
        session,
        api,
        flags,
        connected,
    } = input;
    let window = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .title("Settings")
        .default_width(640)
        .default_height(600)
        .build();
    window.add_css_class("settings-window");
    let header = gtk::HeaderBar::new();
    let title = Label::new(Some("Settings"));
    title.add_css_class("window-title");
    header.set_title_widget(Some(&title));
    window.set_titlebar(Some(&header));
    let layout = GtkBox::new(Orientation::Vertical, 0);
    let book = gtk::Stack::new();
    book.set_vexpand(true);
    let tabs = gtk::StackSwitcher::builder()
        .stack(&book)
        .halign(gtk::Align::Center)
        .margin_top(2)
        .margin_bottom(14)
        .css_classes(["settings-tabs"])
        .build();
    layout.append(&tabs);
    layout.append(&book);
    let general = page(&book, "General");
    let starting = group(&general);
    let startup = entry(
        &starting,
        "Auto connect",
        "Off, Fastest, a country code (GR), or a server (CH\u{2011}GR#1).",
        &prefs.startup,
    );
    let minimized = switch(&starting, "Start app minimized", "", prefs.minimized);
    let pins = entry(
        &starting,
        "Pinned tray connections",
        "Country codes and server names, separated by commas.",
        &prefs.pins.join(", "),
    );
    let sharing = group(&general);
    let telemetry = switch(
        &sharing,
        "Share anonymous usage statistics",
        "Send connection outcome, protocol, plan tier and connection time to Proton.",
        prefs.telemetry,
    );
    let crashes = switch(
        &sharing,
        "Share anonymous crash reports",
        "Send only the client version and the source location of a crash.",
        prefs.crash_reports,
    );
    crate::support::release_channel(&general);
    let connection = page(&book, "Connection");
    let t = &prefs.tunnel;
    let mut protocols = Protocol::ALL.to_vec();
    let has_protun = flags.contains("ProTunV1")
        && [
            "/usr/lib/NetworkManager/VPN",
            "/usr/lib64/NetworkManager/VPN",
            "/etc/NetworkManager/VPN",
        ]
        .iter()
        .any(|dir| {
            std::fs::read_dir(Path::new(dir))
                .into_iter()
                .flatten()
                .flatten()
                .any(|f| {
                    std::fs::read_to_string(f.path()).is_ok_and(|s| {
                        s.lines().any(|line| {
                            line.trim() == "service=org.freedesktop.NetworkManager.protun"
                        })
                    })
                })
        });
    let capture_dir = if has_protun {
        let dir = entry(
            &group(&general),
            "Packet capture directory",
            "A capture records tunnel traffic. Recording stops when Settings closes.",
            &prefs.capture_directory.to_string_lossy(),
        );
        if connected && prefs.tunnel.protocol.protun() {
            crate::support::capture_controls(&general, &dir);
        }
        Some(dir)
    } else {
        None
    };
    protocols.retain(|(p, _)| !p.protun() || has_protun || *p == t.protocol);
    let names: Vec<_> = protocols.iter().map(|(_, n)| *n).collect();
    let tunnel = group(&connection);
    let protocol = choice(
        &tunnel,
        "VPN protocol",
        if connected {
            "Disconnect first to change it."
        } else if has_protun {
            ""
        } else {
            "Smart and Stealth require the Proton NetworkManager plugin and Proton protocol availability for this account."
        },
        &names,
        protocols
            .iter()
            .position(|(p, _)| *p == t.protocol)
            .unwrap_or(0),
    );
    let accelerator = switch(&tunnel, "VPN Accelerator", "", t.accelerator);
    let nat = switch(&tunnel, "Moderate NAT", "", t.moderate_nat);
    let ipv6 = switch(
        &tunnel,
        "IPv6",
        "Use IPv6 inside the VPN on compatible servers.",
        t.ipv6,
    );
    let dns = entry(
        &group(&connection),
        "Custom DNS",
        "Comma-separated IP addresses. Leave empty to use Proton DNS.",
        &t.dns
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
    );
    dns.set_placeholder_text(Some("Proton DNS"));
    let features_page = page(&book, "Features");
    let features = group(&features_page);
    let netshield = choice(
        &features,
        "NetShield",
        "",
        &["Off", "Block malware", "Block malware, ads and trackers"],
        t.netshield as usize,
    );
    let port = switch(
        &features,
        "Port forwarding",
        "Use a P2P server. Its assigned port appears in the connection card.",
        t.port_forwarding,
    );
    let ks = choice(
        &features,
        "Kill switch",
        &format!(
            "Standard blocks traffic after a failure until you disconnect or turn it off. Advanced also blocks while disconnected and after reboot.{}",
            if connected {
                " Disconnect first to change it."
            } else {
                ""
            }
        ),
        &["Off", "Standard", "Advanced"],
        t.kill_switch as usize,
    );
    let split = choice(
        &features,
        "Split tunneling",
        "Apply rules to selected applications and IP ranges.",
        &["Off", "Include only", "Exclude"],
        t.split.mode as usize,
    );
    let apps = entry(
        &features,
        "Applications",
        "Absolute executable paths, separated by commas.",
        &t.split.apps.join(", "),
    );
    let ranges = entry(
        &features,
        "IP ranges",
        "Addresses or CIDR networks, separated by commas.",
        &t.split.ranges.join(", "),
    );
    // These rules only apply while split tunneling is on.
    let show_rules = {
        let rules = [&apps, &ranges].map(|field| field.parent());
        move |split: &DropDown| {
            for rule in rules.iter().flatten() {
                rule.set_visible(split.selected() != 0);
            }
        }
    };
    show_rules(&split);
    split.connect_selected_notify(show_rules);
    let support = Label::builder()
        .wrap(true)
        .xalign(0.)
        .visible(false)
        .css_classes(["setting-hint"])
        .build();
    support.connect_label_notify(|label| label.set_visible(!label.text().is_empty()));
    features_page.append(&support);
    let account = page(&book, "Account");
    let user = GtkBox::new(Orientation::Horizontal, 14);
    user.set_margin_top(16);
    user.set_margin_bottom(16);
    user.set_margin_start(16);
    user.set_margin_end(16);
    let avatar = gtk::Image::builder()
        .icon_name("avatar-default-symbolic")
        .pixel_size(20)
        .css_classes(["account-icon"])
        .build();
    user.append(&avatar);
    let user_text = GtkBox::new(Orientation::Vertical, 2);
    user_text.set_valign(gtk::Align::Center);
    user_text.append(
        &Label::builder()
            .label(&session.username)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .xalign(0.)
            .css_classes(["section-title"])
            .build(),
    );
    user.append(&user_text);
    group(&account).append(&user);
    let plan = Label::builder()
        .label("Loading VPN plan…")
        .wrap(true)
        .xalign(0.)
        .css_classes(["subtitle"])
        .build();
    user_text.append(&plan);
    let account_actions = GtkBox::new(Orientation::Horizontal, 8);
    let refresh = Button::with_label("Refresh account details");
    account_actions.append(&refresh);
    account_actions.append(&gtk::LinkButton::with_label(
        "https://account.protonvpn.com/account",
        "Manage account",
    ));
    account.append(&account_actions);
    let api_ip = api.api_ip;
    let on_tier = std::rc::Rc::new(on_tier);
    refresh.connect_clicked({
      let pins=pins.clone();let startup=startup.clone();let dns=dns.clone();
      let accelerator=accelerator.clone();let nat=nat.clone();let netshield=netshield.clone();let port=port.clone();let apps=apps.clone();let ranges=ranges.clone();let split=split.clone();
      move |button| {
        let api = api.clone();
        let session = session.clone();
        button.set_sensitive(false);
        let button = button.clone();
        let plan = plan.clone();
        let accelerator=accelerator.clone();let nat=nat.clone();let netshield=netshield.clone();let port=port.clone();let apps=apps.clone();let ranges=ranges.clone();let split=split.clone();
        let support=support.clone();let on_tier=on_tier.clone();
        let pins=pins.clone();let startup=startup.clone();let dns=dns.clone();let restricted=flags.contains("FreeRescope");
        let task = crate::runtime().spawn(async move { tokio::join!(api.vpn_account(&session),services::available(services::SPLIT)) });
        gtk::glib::spawn_future_local(async move {
            match task.await {
                Ok((Ok(account),service)) => {
                    let paid = account.max_tier > 0;
                    on_tier(account.max_tier);
                    pins.set_sensitive(paid || !restricted);startup.set_sensitive(paid || !restricted);
                    dns.set_sensitive(paid);
                    plan.set_text(&format!("VPN plan: {}",account.plan.as_deref().unwrap_or(if account.max_tier == 0 {"Free"} else {"Paid"})));
                    for c in [&accelerator,&nat,&port] {c.set_sensitive(paid);}
                    netshield.set_sensitive(paid);
                    split.set_sensitive(paid);
                    apps.set_sensitive(paid && (service || !apps.text().is_empty())); ranges.set_sensitive(paid);
                    if !paid {
                        nat.set_active(false);port.set_active(false);netshield.set_selected(0);split.set_selected(0);dns.set_text("");
                        support.set_text("NetShield, Moderate NAT, VPN Accelerator, port forwarding and split tunneling are paid-plan features.");
                    } else if !service {
                        support.set_text("IP ranges are available. Application rules also require proton-vpn-daemon.");
                    } else {support.set_text("");}
                }
                Ok((Err(e),_)) => plan.set_text(&format!("Account refresh failed: {e}")),
                Err(e) => plan.set_text(&format!("Account refresh failed: {e}")),
            }
            button.set_sensitive(true);
        });
    }});
    refresh.emit_clicked();
    split.set_sensitive(false);
    if connected {
        ks.set_sensitive(false);
        protocol.set_sensitive(false);
    }
    let message = Label::builder()
        .wrap(true)
        .xalign(0.0)
        .max_width_chars(34)
        .halign(gtk::Align::Start)
        .focusable(true)
        .visible(false)
        .build();
    message.add_css_class("settings-message");
    message.connect_label_notify(|label| label.set_visible(!label.text().is_empty()));
    if connected {
        message.set_text("Saving changed tunnel settings reconnects to the same server.");
    }
    let footer = GtkBox::new(Orientation::Horizontal, 20);
    footer.add_css_class("settings-footer");
    let note = GtkBox::new(Orientation::Vertical, 0);
    note.set_hexpand(true);
    note.set_valign(gtk::Align::Center);
    note.append(&message);
    footer.append(&note);
    let actions = GtkBox::new(Orientation::Horizontal, 10);
    actions.set_valign(gtk::Align::Center);
    let cancel = Button::with_label("Cancel");
    cancel.connect_clicked(gtk::glib::clone!(
        #[weak]
        window,
        move |_| window.close()
    ));
    actions.append(&cancel);
    let save = Button::with_label("Save settings");
    save.add_css_class("suggested-action");
    actions.append(&save);
    footer.append(&actions);
    layout.append(&footer);
    window.set_child(Some(&layout));
    save.connect_clicked({
        let window = window.downgrade();
        let on_save = std::rc::Rc::new(on_save);
        move |_| {
            let Some(window) = window.upgrade() else {
                return;
            };
            let build = || -> Result<Preferences> {
                let mut next = prefs.clone();
                next.telemetry = telemetry.is_active();
                next.crash_reports = crashes.is_active();
                next.startup = startup.text().trim().to_uppercase();
                if next.startup == "OFF" {
                    next.startup.clear();
                }
                next.minimized = minimized.is_active();
                if let Some(dir) = &capture_dir {
                    next.capture_directory = std::path::PathBuf::from(dir.text().trim());
                    ensure!(
                        next.capture_directory.as_os_str().is_empty()
                            || (next.capture_directory.is_absolute()
                                && next.capture_directory.is_dir()),
                        "Choose an existing absolute capture directory."
                    );
                }
                next.pins = parts(&pins).into_iter().map(|s| s.to_uppercase()).collect();
                let valid =
                    |s: &str| s == "FASTEST" || crate::ui::valid_country_code(s) || s.contains('#');
                ensure!(
                    next.startup.is_empty() || valid(&next.startup),
                    "Invalid auto-connect destination."
                );
                ensure!(
                    next.pins.iter().all(|s| valid(s)),
                    "Invalid pinned destination."
                );
                next.tunnel = TunnelOptions {
                    protocol: protocols[protocol.selected() as usize].0,
                    ipv6: ipv6.is_active(),
                    dns: parts(&dns)
                        .iter()
                        .map(|s| {
                            s.parse::<IpAddr>()
                                .with_context(|| format!("Invalid DNS address: {s}"))
                        })
                        .collect::<Result<_>>()?,
                    accelerator: accelerator.is_active(),
                    moderate_nat: nat.is_active(),
                    netshield: netshield.selected() as u8,
                    port_forwarding: port.is_active(),
                    kill_switch: [KillSwitch::Off, KillSwitch::Standard, KillSwitch::Advanced]
                        [ks.selected() as usize],
                    split: Split {
                        mode: [SplitMode::Off, SplitMode::Include, SplitMode::Exclude]
                            [split.selected() as usize],
                        apps: parts(&apps),
                        ranges: parts(&ranges),
                    },
                };
                next.validate()?;
                Ok(next)
            };
            let next = match build() {
                Ok(p) => p,
                Err(e) => {
                    message.add_css_class("error");
                    message.set_text(&e.to_string());
                    message.grab_focus();
                    return;
                }
            };
            let old = prefs.tunnel.kill_switch;
            let new = next.tunnel.kill_switch;
            let send = next.clone();
            window.set_sensitive(false);
            window.set_deletable(false);
            let task = crate::runtime().spawn(async move {
                if old != new {
                    crate::guard::set(
                        if new == KillSwitch::Advanced {
                            new
                        } else {
                            KillSwitch::Off
                        },
                        api_ip,
                    )
                    .await?;
                }
                if let Err(e) = send.save() {
                    if old != new {
                        crate::guard::set(
                            if old == KillSwitch::Advanced {
                                old
                            } else {
                                KillSwitch::Off
                            },
                            api_ip,
                        )
                        .await?;
                    }
                    return Err(e);
                }
                Ok(())
            });
            let message = message.clone();
            let on_save = on_save.clone();
            gtk::glib::spawn_future_local(async move {
                match crate::joined(task).await {
                    Ok(()) => {
                        on_save(next);
                        window.close();
                    }
                    Err(e) => {
                        window.set_sensitive(true);
                        window.set_deletable(true);
                        message.add_css_class("error");
                        message.set_text(&format!("{e:#}"));
                        message.grab_focus();
                    }
                }
            });
        }
    });
    window.present();
    window
}
