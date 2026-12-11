//! Security tab (step 1: read-only status).
//!
//! One row per check from `org.hp.omen.Security`, with a coloured badge, a
//! short explanation, and — when something should be looked at — how to fix
//! it plus the technical details.

use crate::i18n;
use crate::settings_backup_ui::on_runtime;
use adw::prelude::*;
use gtk::glib;
use libadwaita as adw;
use omen_types::{HistoryEntry, SecurityCheck, SecurityLevel, SecurityStatus};
use std::cell::RefCell;
use std::rc::Rc;

/// (title, description, fix) translation keys for a check id.
fn keys(id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match id {
        "authorization" => (
            "sec_authorization",
            "sec_authorization_desc",
            "sec_authorization_fix",
        ),
        "secure_boot" => (
            "sec_secure_boot",
            "sec_secure_boot_desc",
            "sec_secure_boot_fix",
        ),
        "module_signing" => (
            "sec_module_signing",
            "sec_module_signing_desc",
            "sec_module_signing_fix",
        ),
        "tpm" => ("sec_tpm", "sec_tpm_desc", "sec_tpm_fix"),
        "lockdown" => ("sec_lockdown", "sec_lockdown_desc", "sec_lockdown_fix"),
        "cpu_vulnerabilities" => (
            "sec_cpu_vulnerabilities",
            "sec_cpu_vulnerabilities_desc",
            "sec_cpu_vulnerabilities_fix",
        ),
        "bios" => ("sec_bios", "sec_bios_desc", "sec_bios_fix"),
        "firmware" => ("sec_firmware", "sec_firmware_desc", "sec_firmware_fix"),
        "disk_encryption" => (
            "sec_disk_encryption",
            "sec_disk_encryption_desc",
            "sec_disk_encryption_fix",
        ),
        "firewall" => ("sec_firewall", "sec_firewall_desc", "sec_firewall_fix"),
        "undervolt" => ("sec_undervolt", "sec_undervolt_desc", "sec_undervolt_fix"),
        _ => return None,
    })
}

fn badge_class(level: SecurityLevel) -> &'static str {
    match level {
        SecurityLevel::Ok => "badge-ok",
        SecurityLevel::Warn => "badge-warn",
        SecurityLevel::Bad => "badge-err",
        SecurityLevel::Info | SecurityLevel::Unknown => "badge-neutral",
    }
}

fn level_text(level: SecurityLevel) -> &'static str {
    i18n::t(match level {
        SecurityLevel::Ok => "sec_level_ok",
        SecurityLevel::Info => "sec_level_info",
        SecurityLevel::Warn => "sec_level_warn",
        SecurityLevel::Bad => "sec_level_bad",
        SecurityLevel::Unknown => "sec_level_unknown",
    })
}

/// Rows that need attention (yellow or red).
pub(crate) fn review_count(st: &SecurityStatus) -> usize {
    st.checks
        .iter()
        .filter(|c| matches!(c.level, SecurityLevel::Warn | SecurityLevel::Bad))
        .count()
}

fn format_time(unix: u64) -> String {
    glib::DateTime::from_unix_local(unix as i64)
        .and_then(|d| d.format("%x %H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn small_label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .halign(gtk::Align::Start)
        .xalign(0.0)
        .wrap(true)
        .selectable(true)
        .css_classes(classes.to_vec())
        .build()
}

fn build_row(c: &SecurityCheck) -> gtk::Widget {
    let (title, desc, fix) = match keys(&c.id) {
        Some((t, d, f)) => (i18n::t(t).to_string(), i18n::t(d), Some(i18n::t(f))),
        None => (c.id.clone(), "", None),
    };

    let value = if c.value.is_empty() {
        level_text(c.level).to_string()
    } else {
        c.value.clone()
    };
    let badge = gtk::Label::builder()
        .label(value)
        .css_classes([badge_class(c.level)])
        .valign(gtk::Align::Center)
        .tooltip_text(level_text(c.level))
        .build();

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(8)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .build();
    let needs_fix = matches!(
        c.level,
        SecurityLevel::Warn | SecurityLevel::Bad | SecurityLevel::Info
    );
    if let (true, Some(fix)) = (needs_fix, fix) {
        body.append(&small_label(fix, &["os-section-desc"]));
    }
    for d in &c.details {
        body.append(&small_label(d, &["os-mono", "dim-label"]));
    }

    if body.first_child().is_none() {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(desc)
            .build();
        row.add_suffix(&badge);
        return row.upcast();
    }
    let row = adw::ExpanderRow::builder()
        .title(title)
        .subtitle(desc)
        .build();
    row.add_suffix(&badge);
    row.add_row(&body);
    row.upcast()
}

/// How many history entries the tab shows.
const HISTORY_ROWS: u32 = 50;

fn outcome_badge(outcome: &str) -> (&'static str, &'static str) {
    if outcome.starts_with("denied") {
        ("badge-err", i18n::t("sec_outcome_denied"))
    } else {
        ("badge-ok", i18n::t("sec_outcome_allowed"))
    }
}

/// "omen-gui (alice)" / "alice" / "uid 1000".
pub(crate) fn who(e: &HistoryEntry) -> String {
    let user = if !e.user.is_empty() {
        e.user.clone()
    } else {
        e.uid.map(|u| format!("uid {u}")).unwrap_or_default()
    };
    match (e.process.is_empty(), user.is_empty()) {
        (false, false) => format!("{} ({})", e.process, user),
        (false, true) => e.process.clone(),
        _ => user,
    }
}

fn build_history_row(e: &HistoryEntry) -> gtk::Widget {
    let title = if e.count > 1 {
        format!("{} ×{}", e.action, e.count)
    } else {
        e.action.clone()
    };
    let mut sub = format!("{} · {}", format_time(e.time), who(e));
    if !e.args.is_empty() {
        sub.push_str(" · ");
        sub.push_str(&e.args);
    }
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&title).as_str())
        .subtitle(glib::markup_escape_text(&sub).as_str())
        .subtitle_lines(2)
        .build();
    let (class, text) = outcome_badge(&e.outcome);
    row.add_suffix(
        &gtk::Label::builder()
            .label(text)
            .css_classes([class])
            .valign(gtk::Align::Center)
            .tooltip_text(e.outcome.as_str())
            .build(),
    );
    row.upcast()
}

pub fn build_page() -> gtk::Box {
    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .build();

    // ── Header + overall badge ─────────────────────────────────
    let hdr = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .margin_bottom(4)
        .build();
    let hdr_txt = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .build();
    hdr_txt.append(
        &gtk::Label::builder()
            .label(i18n::t("title_security"))
            .css_classes(["page-title"])
            .halign(gtk::Align::Start)
            .build(),
    );
    hdr_txt.append(
        &gtk::Label::builder()
            .label(i18n::t("security_desc"))
            .css_classes(["os-section-desc"])
            .halign(gtk::Align::Start)
            .wrap(true)
            .build(),
    );
    hdr.append(&hdr_txt);
    let overall = gtk::Label::builder()
        .css_classes(["badge-neutral"])
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    hdr.append(&overall);
    page.append(&hdr);

    let error = gtk::Label::builder()
        .label(i18n::t("sec_unavailable"))
        .css_classes(["os-section-desc", "error"])
        .halign(gtk::Align::Start)
        .wrap(true)
        .visible(false)
        .build();
    page.append(&error);

    // ── Privacy (step 5) ───────────────────────────────────────
    page.append(&crate::privacy_ui::build_group());
    page.append(&crate::alerts_ui::build_group());

    // ── Status list ────────────────────────────────────────────
    let group = adw::PreferencesGroup::builder()
        .title(i18n::t("sec_group_status"))
        .build();
    let fw_btn = gtk::Button::builder()
        .label(i18n::t("sec_check_firmware"))
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    group.set_header_suffix(Some(&fw_btn));
    page.append(&group);

    let footer = gtk::Label::builder()
        .css_classes(["dim-label", "caption"])
        .halign(gtk::Align::Start)
        .visible(false)
        .build();
    page.append(&footer);

    // ── Change history (step 3) ────────────────────────────────
    let hist_group = adw::PreferencesGroup::builder()
        .title(i18n::t("sec_history_title"))
        .description(i18n::t("sec_history_desc"))
        .build();
    page.append(&hist_group);
    let hist_rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    let show_history: Rc<dyn Fn(Result<Vec<HistoryEntry>, String>)> = {
        let (g, rows) = (hist_group.clone(), hist_rows.clone());
        Rc::new(move |res| {
            for r in rows.borrow_mut().drain(..) {
                g.remove(&r);
            }
            let entries = res.unwrap_or_default();
            if entries.is_empty() {
                let r: gtk::Widget = adw::ActionRow::builder()
                    .title(i18n::t("sec_history_empty"))
                    .build()
                    .upcast();
                g.add(&r);
                rows.borrow_mut().push(r);
            }
            for e in &entries {
                let r = build_history_row(e);
                g.add(&r);
                rows.borrow_mut().push(r);
            }
        })
    };

    let rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));

    let show: Rc<dyn Fn(Result<SecurityStatus, String>)> = {
        let (group, overall, error, footer, rows) = (
            group.clone(),
            overall.clone(),
            error.clone(),
            footer.clone(),
            rows.clone(),
        );
        Rc::new(move |res| {
            let st = match res {
                Ok(st) => st,
                Err(e) => {
                    eprintln!("Security status: {e}");
                    error.set_visible(true);
                    return;
                }
            };
            error.set_visible(false);
            for r in rows.borrow_mut().drain(..) {
                group.remove(&r);
            }
            for c in &st.checks {
                let r = build_row(c);
                group.add(&r);
                rows.borrow_mut().push(r);
            }
            let n = review_count(&st);
            overall.set_css_classes(&[if n == 0 { "badge-ok" } else { "badge-warn" }]);
            overall.set_label(&if n == 0 {
                i18n::t("sec_overall_ok").to_string()
            } else {
                i18n::t("sec_overall_review").replace("{n}", &n.to_string())
            });
            overall.set_visible(true);
            if st.online_checked_at > 0 {
                footer.set_label(
                    &i18n::t("sec_last_checked").replace("{t}", &format_time(st.online_checked_at)),
                );
                footer.set_visible(true);
            }
        })
    };

    {
        let show = show.clone();
        fw_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            btn.set_label(i18n::t("sec_checking"));
            let (show, btn) = (show.clone(), btn.clone());
            glib::spawn_future_local(async move {
                show(on_runtime(crate::daemon_client::check_security_online_async()).await);
                btn.set_label(i18n::t("sec_check_firmware"));
                btn.set_sensitive(true);
            });
        });
    }

    // Read whenever the page is shown (cheap local checks). The first time,
    // also run the slower firmware check unless the daemon already has one.
    {
        let show = show.clone();
        let fw_btn = fw_btn.clone();
        let first = Rc::new(std::cell::Cell::new(true));
        let show_history = show_history.clone();
        page.connect_map(move |_| {
            let (show, fw_btn, first) = (show.clone(), fw_btn.clone(), first.clone());
            let show_history = show_history.clone();
            glib::spawn_future_local(async move {
                show_history(
                    on_runtime(crate::daemon_client::get_security_history_async(
                        HISTORY_ROWS,
                    ))
                    .await,
                );
                let res = on_runtime(crate::daemon_client::get_security_status_async()).await;
                let run_online =
                    first.replace(false) && res.as_ref().is_ok_and(|s| s.online_checked_at == 0);
                show(res);
                if run_online {
                    fw_btn.emit_clicked();
                }
            });
        });
    }

    page
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_daemon_check_has_translations() {
        for id in [
            "authorization",
            "secure_boot",
            "module_signing",
            "tpm",
            "lockdown",
            "cpu_vulnerabilities",
            "bios",
            "firmware",
            "disk_encryption",
            "firewall",
            "undervolt",
        ] {
            let (t, d, f) = keys(id).expect(id);
            for k in [t, d, f] {
                assert_ne!(i18n::t(k), k, "missing English text for {k}");
            }
        }
    }

    #[test]
    fn history_caller_text() {
        let mut e = HistoryEntry {
            process: "omen-gui".into(),
            user: "alice".into(),
            uid: Some(1000),
            ..Default::default()
        };
        assert_eq!(who(&e), "omen-gui (alice)");
        e.user.clear();
        assert_eq!(who(&e), "omen-gui (uid 1000)");
        e.process.clear();
        assert_eq!(who(&e), "uid 1000");
    }

    #[test]
    fn counts_rows_to_review() {
        let c = |level| SecurityCheck {
            level,
            ..Default::default()
        };
        let st = SecurityStatus {
            checks: vec![
                c(SecurityLevel::Ok),
                c(SecurityLevel::Info),
                c(SecurityLevel::Warn),
                c(SecurityLevel::Bad),
                c(SecurityLevel::Unknown),
            ],
            online_checked_at: 0,
        };
        assert_eq!(review_count(&st), 2);
    }
}
