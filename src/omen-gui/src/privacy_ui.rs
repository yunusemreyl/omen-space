//! Security tab, step 5: Privacy group (camera off, camera in use,
//! microphone mute, privacy mode).
//!
//! The camera is switched by the daemon (USB de-authorize). The microphone
//! is per user, so it's muted here through PipeWire (`wpctl`), or
//! PulseAudio (`pactl`) as a fallback.

use crate::i18n;
use crate::settings_backup_ui::on_runtime;
use adw::prelude::*;
use gtk::glib;
use libadwaita as adw;
use omen_types::PrivacyStatus;
use std::cell::Cell;
use std::process::Command;
use std::rc::Rc;

/// `wpctl get-volume @DEFAULT_AUDIO_SOURCE@` → muted?
pub(crate) fn parse_wpctl_muted(out: &str) -> Option<bool> {
    out.trim()
        .starts_with("Volume:")
        .then(|| out.contains("[MUTED]"))
}

/// `pactl get-source-mute @DEFAULT_SOURCE@` → muted?
pub(crate) fn parse_pactl_muted(out: &str) -> Option<bool> {
    let v = out.trim().strip_prefix("Mute:")?.trim();
    Some(v == "yes")
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `None` = no audio server / no microphone.
pub fn mic_muted() -> Option<bool> {
    run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SOURCE@"])
        .and_then(|o| parse_wpctl_muted(&o))
        .or_else(|| {
            run("pactl", &["get-source-mute", "@DEFAULT_SOURCE@"])
                .and_then(|o| parse_pactl_muted(&o))
        })
}

pub fn set_mic_muted(muted: bool) -> bool {
    let v = if muted { "1" } else { "0" };
    run("wpctl", &["set-mute", "@DEFAULT_AUDIO_SOURCE@", v]).is_some()
        || run("pactl", &["set-source-mute", "@DEFAULT_SOURCE@", v]).is_some()
}

pub(crate) fn camera_subtitle(st: &PrivacyStatus) -> String {
    if !st.camera_present {
        return i18n::t("priv_camera_none").to_string();
    }
    let state = if !st.camera_enabled {
        i18n::t("priv_camera_off").to_string()
    } else if st.camera_users.is_empty() {
        i18n::t("priv_camera_idle").to_string()
    } else {
        i18n::t("priv_camera_in_use").replace("{apps}", &st.camera_users.join(", "))
    };
    if st.camera_name.is_empty() {
        state
    } else {
        format!("{} · {}", st.camera_name, state)
    }
}

fn toast(widget: &impl IsA<gtk::Widget>, msg: &str) {
    crate::undervolt_trial::toast(widget.root().as_ref(), msg);
}

pub fn build_group() -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(i18n::t("priv_title"))
        .description(i18n::t("priv_desc"))
        .build();

    let mode = adw::SwitchRow::builder()
        .title(i18n::t("priv_mode"))
        .subtitle(i18n::t("priv_mode_sub"))
        .build();
    let camera = adw::SwitchRow::builder()
        .title(i18n::t("priv_camera"))
        .build();
    let mic = adw::SwitchRow::builder().title(i18n::t("priv_mic")).build();
    let in_use = gtk::Image::builder()
        .icon_name("camera-web-symbolic")
        .css_classes(["error"])
        .tooltip_text(i18n::t("priv_camera_in_use_tip"))
        .visible(false)
        .build();
    camera.add_prefix(&in_use);
    group.add(&mode);
    group.add(&camera);
    group.add(&mic);

    // Set while the switches are updated from the system, so their
    // notify handlers don't act on it.
    let syncing = Rc::new(Cell::new(false));

    let show: Rc<dyn Fn(Option<PrivacyStatus>)> = {
        let (mode, camera, mic, in_use, syncing) = (
            mode.clone(),
            camera.clone(),
            mic.clone(),
            in_use.clone(),
            syncing.clone(),
        );
        Rc::new(move |st| {
            syncing.set(true);
            let muted = mic_muted();
            if let Some(st) = &st {
                camera.set_sensitive(st.camera_present);
                camera.set_active(st.camera_present && st.camera_enabled);
                camera.set_subtitle(&glib::markup_escape_text(&camera_subtitle(st)));
                in_use.set_visible(st.camera_enabled && !st.camera_users.is_empty());
            }
            mic.set_sensitive(muted.is_some());
            mic.set_active(muted == Some(false));
            mic.set_subtitle(i18n::t(match muted {
                Some(true) => "priv_mic_muted",
                Some(false) => "priv_mic_on",
                None => "priv_mic_none",
            }));
            let cam_off = st
                .as_ref()
                .is_none_or(|s| !s.camera_present || !s.camera_enabled);
            mode.set_active(cam_off && muted != Some(false));
            syncing.set(false);
        })
    };

    let refresh: Rc<dyn Fn()> = {
        let show = show.clone();
        Rc::new(move || {
            let show = show.clone();
            glib::spawn_future_local(async move {
                show(
                    on_runtime(crate::daemon_client::get_privacy_async())
                        .await
                        .ok(),
                );
            });
        })
    };

    let set_camera: Rc<dyn Fn(bool)> = {
        let (camera, show) = (camera.clone(), show.clone());
        Rc::new(move |on: bool| {
            let (camera, show) = (camera.clone(), show.clone());
            glib::spawn_future_local(async move {
                let res = on_runtime(crate::daemon_client::set_camera_enabled_async(on)).await;
                if let Err(e) = &res {
                    toast(&camera, e);
                }
                // Re-read either way so the switch shows the real state.
                show(
                    on_runtime(crate::daemon_client::get_privacy_async())
                        .await
                        .ok(),
                );
            });
        })
    };

    {
        let (syncing, set_camera) = (syncing.clone(), set_camera.clone());
        camera.connect_active_notify(move |r| {
            if !syncing.get() {
                set_camera(r.is_active());
            }
        });
    }
    {
        let (syncing, refresh) = (syncing.clone(), refresh.clone());
        mic.connect_active_notify(move |r| {
            if syncing.get() {
                return;
            }
            if !set_mic_muted(!r.is_active()) {
                toast(r, i18n::t("priv_mic_failed"));
            }
            refresh();
        });
    }
    {
        let (syncing, set_camera, refresh) = (syncing.clone(), set_camera.clone(), refresh.clone());
        mode.connect_active_notify(move |r| {
            if syncing.get() {
                return;
            }
            let on = r.is_active();
            set_mic_muted(on);
            set_camera(!on);
            refresh();
        });
    }

    // Refresh when shown and every 3 s while visible (camera in use changes).
    {
        let refresh = refresh.clone();
        group.connect_map(move |_| refresh());
    }
    {
        let (g, refresh) = (group.downgrade(), refresh.clone());
        glib::timeout_add_seconds_local(3, move || {
            let Some(g) = g.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if g.is_mapped() {
                refresh();
            }
            glib::ControlFlow::Continue
        });
    }

    group
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wpctl_and_pactl_output() {
        assert_eq!(parse_wpctl_muted("Volume: 1.00\n"), Some(false));
        assert_eq!(parse_wpctl_muted("Volume: 0.40 [MUTED]\n"), Some(true));
        assert_eq!(parse_wpctl_muted("Object not found\n"), None);
        assert_eq!(parse_pactl_muted("Mute: yes\n"), Some(true));
        assert_eq!(parse_pactl_muted("Mute: no\n"), Some(false));
        assert_eq!(parse_pactl_muted(""), None);
    }

    #[test]
    fn camera_text() {
        let mut st = PrivacyStatus {
            camera_present: true,
            camera_enabled: true,
            camera_name: "HP Wide Vision HD Camera".into(),
            camera_users: vec!["zoom".into()],
        };
        let t = camera_subtitle(&st);
        assert!(t.starts_with("HP Wide Vision HD Camera · "));
        assert!(t.contains("zoom"));
        st.camera_enabled = false;
        assert_eq!(
            camera_subtitle(&st),
            format!("HP Wide Vision HD Camera · {}", i18n::t("priv_camera_off"))
        );
    }
}
