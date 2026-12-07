//! Settings → Backup & Restore: export every setting to one JSON file and import
//! it again. The daemon handles its own settings (`org.hp.omen.Settings`); this
//! page adds and restores the user's GUI preferences and presets.

use crate::i18n;
use adw::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use omen_types::settings_backup as backup;

pub fn build_group(window: &adw::ApplicationWindow) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(i18n::t("backup_group"))
        .description(i18n::t("backup_group_desc"))
        .build();

    let export_row = adw::ActionRow::builder()
        .title(i18n::t("backup_export"))
        .subtitle(i18n::t("backup_export_sub"))
        .build();
    let export_btn = gtk::Button::builder()
        .label(i18n::t("btn_export"))
        .valign(gtk::Align::Center)
        .build();
    export_row.add_suffix(&export_btn);
    group.add(&export_row);

    let import_row = adw::ActionRow::builder()
        .title(i18n::t("backup_import"))
        .subtitle(i18n::t("backup_import_sub"))
        .build();
    let import_btn = gtk::Button::builder()
        .label(i18n::t("btn_import"))
        .valign(gtk::Align::Center)
        .build();
    import_row.add_suffix(&import_btn);
    group.add(&import_row);

    {
        let window = window.clone();
        let row = export_row.clone();
        export_btn.connect_clicked(move |btn| {
            let (window, row, btn) = (window.clone(), row.clone(), btn.clone());
            glib::spawn_future_local(async move {
                btn.set_sensitive(false);
                export_flow(&window, &row).await;
                btn.set_sensitive(true);
            });
        });
    }
    {
        let window = window.clone();
        import_btn.connect_clicked(move |btn| {
            let (window, btn) = (window.clone(), btn.clone());
            glib::spawn_future_local(async move {
                btn.set_sensitive(false);
                import_flow(&window).await;
                btn.set_sensitive(true);
            });
        });
    }

    group
}

/// Run a daemon call on the shared tokio runtime and await it from the GTK loop.
pub(crate) async fn on_runtime<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    crate::daemon_client::get_runtime().spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.await
        .unwrap_or_else(|_| Err("the request was cancelled".to_string()))
}

fn json_filter() -> gtk::FileFilter {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(i18n::t("backup_file_filter")));
    filter.add_pattern("*.json");
    filter.add_mime_type("application/json");
    filter
}

async fn export_flow(window: &adw::ApplicationWindow, row: &adw::ActionRow) {
    let text = match on_runtime(crate::daemon_client::export_settings_async()).await {
        Ok(t) => t,
        Err(e) => return show_message(window, i18n::t("backup_export_failed"), &e),
    };
    let mut bundle: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return show_message(window, i18n::t("backup_export_failed"), &e.to_string()),
    };
    if let Some(dir) = backup::user_config_dir() {
        backup::add_user_settings(&mut bundle, &dir);
    }
    let out = serde_json::to_string_pretty(&bundle).unwrap_or_default();

    let dialog = gtk::FileDialog::builder()
        .title(i18n::t("backup_export"))
        .initial_name(backup::default_file_name(&bundle))
        .default_filter(&json_filter())
        .modal(true)
        .build();
    // Cancelling the dialog is not an error.
    let Ok(file) = dialog.save_future(Some(window)).await else {
        return;
    };
    let Some(path) = file.path() else {
        return show_message(window, i18n::t("backup_export_failed"), "not a local file");
    };
    match std::fs::write(&path, out) {
        Ok(()) => row.set_subtitle(&format!(
            "{} {}",
            i18n::t("backup_saved_to"),
            glib::markup_escape_text(&path.display().to_string())
        )),
        Err(e) => show_message(
            window,
            i18n::t("backup_export_failed"),
            &format!("{}: {}", path.display(), e),
        ),
    }
}

async fn import_flow(window: &adw::ApplicationWindow) {
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&json_filter());
    let dialog = gtk::FileDialog::builder()
        .title(i18n::t("backup_import"))
        .filters(&filters)
        .modal(true)
        .build();
    let Ok(file) = dialog.open_future(Some(window)).await else {
        return;
    };
    let Some(path) = file.path() else {
        return show_message(window, i18n::t("backup_import_failed"), "not a local file");
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            return show_message(
                window,
                i18n::t("backup_import_failed"),
                &format!("{}: {}", path.display(), e),
            )
        }
    };
    let (bundle, summary) = match backup::summarize(&text) {
        Ok(x) => x,
        Err(e) => return show_message(window, i18n::t("backup_import_failed"), &e),
    };

    if !confirm_import(window, &summary).await {
        return;
    }

    let report = match on_runtime(crate::daemon_client::import_settings_async(text, true)).await {
        Ok(r) => r,
        Err(e) => return show_message(window, i18n::t("backup_import_failed"), &e),
    };
    let report: serde_json::Value = serde_json::from_str(&report).unwrap_or_default();

    let mut restored: Vec<String> = report["imported"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let mut skipped: Vec<String> = report["skipped"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            format!(
                "{}: {}",
                s["section"].as_str().unwrap_or("?"),
                s["reason"].as_str().unwrap_or("")
            )
        })
        .collect();
    if let Some(dir) = backup::user_config_dir() {
        match backup::restore_user_settings(&bundle, &dir) {
            Ok(keys) => restored.extend(keys),
            Err(e) => skipped.push(format!("gui / presets: {}", e)),
        }
    }

    let mut body = format!("{}: {}", i18n::t("backup_restored"), restored.join(", "));
    if !skipped.is_empty() {
        body.push_str(&format!(
            "\n\n{}:\n• {}",
            i18n::t("backup_skipped"),
            skipped.join("\n• ")
        ));
    }
    body.push_str(&format!(
        "\n\n{} {}",
        i18n::t("backup_previous"),
        report["backup"].as_str().unwrap_or("?")
    ));
    body.push_str("\n\n");
    body.push_str(if report["restarting"].as_bool().unwrap_or(false) {
        i18n::t("backup_restarting")
    } else {
        i18n::t("backup_restart_needed")
    });
    show_message(window, i18n::t("backup_imported"), &body);
}

async fn confirm_import(window: &adw::ApplicationWindow, s: &backup::BundleSummary) -> bool {
    let unknown = "?";
    let mut from = format!(
        "{} ({}) · OMEN Space {}",
        if s.product.is_empty() {
            unknown
        } else {
            &s.product
        },
        if s.board_id.is_empty() {
            unknown
        } else {
            &s.board_id
        },
        if s.app_version.is_empty() {
            unknown
        } else {
            &s.app_version
        },
    );
    if !s.created.is_empty() {
        from.push_str(&format!(" · {} {}", i18n::t("backup_saved_on"), s.created));
    }
    let body = format!(
        "{}: {}\n{}: {}\n\n{}",
        i18n::t("backup_from"),
        from,
        i18n::t("backup_includes"),
        s.sections.join(", "),
        i18n::t("backup_import_note"),
    );
    let dialog = adw::MessageDialog::builder()
        .transient_for(window)
        .modal(true)
        .heading(i18n::t("backup_import_confirm"))
        .body(body)
        .build();
    dialog.add_response("cancel", i18n::t("btn_cancel"));
    dialog.add_response("import", i18n::t("backup_import_btn"));
    dialog.set_response_appearance("import", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose_future().await == "import"
}

fn show_message(window: &adw::ApplicationWindow, heading: &str, body: &str) {
    let dialog = adw::MessageDialog::builder()
        .transient_for(window)
        .modal(true)
        .heading(heading)
        .body(body)
        .build();
    dialog.add_response("close", i18n::t("btn_close"));
    dialog.present();
}
