//! Importar un tablero (docs/importacion.md): se elige el fichero con el portal de ficheros (la
//! exportación JSON de Trello o de Aediles, o una hoja de cálculo en CSV; el servidor reconoce el
//! formato por el contenido), se revisa el resumen y se asigna cada persona del fichero a alguien
//! del espacio de trabajo, y se sigue el trabajo en el servidor hasta ver el informe.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use aediles_core::model::{ImportJob, WorkspaceMember};
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use serde_json::{Map, Value, json};

use crate::i18n::fill;
use crate::runtime::run;
use crate::session::Session;
use crate::widgets::common::upload_error;
use crate::window::open_board;

/// Como mucho lo que acepta la API.
const MAX_BYTES: usize = 20 * 1024 * 1024;

struct ImportDialog {
    dialog: adw::Dialog,
    nav: adw::NavigationView,
    /// Los avisos se ven dentro del diálogo (los de la ventana quedan detrás).
    toasts: adw::ToastOverlay,
    session: Session,
    workspace_id: RefCell<String>,
    /// Importación subida y aún sin confirmar (se descarta si se cierra el diálogo).
    pending: RefCell<Option<String>>,
}

pub fn present(session: &Session, parent: &impl IsA<gtk::Widget>) {
    let workspaces = session.replica().sorted_workspaces();
    if workspaces.is_empty() {
        crate::widgets::dialogs::create_workspace(session, parent);
        return;
    }
    let nav = adw::NavigationView::new();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&nav));
    let dialog = adw::Dialog::builder()
        .title(gettext("Import a Board"))
        .content_width(520)
        .content_height(680)
        .child(&toasts)
        .build();
    let view = Rc::new(ImportDialog {
        dialog,
        nav,
        toasts,
        session: session.clone(),
        workspace_id: RefCell::new(workspaces[0].id.clone()),
        pending: RefCell::default(),
    });
    view.intro_page(&workspaces);
    let keep = RefCell::new(Some(view.clone()));
    view.dialog.connect_closed(move |_| {
        if let Some(view) = keep.borrow_mut().take() {
            view.discard_pending();
        }
    });
    view.dialog.present(Some(parent));
}

fn page(title: &str, content: &impl IsA<gtk::Widget>, end: Option<&gtk::Button>) -> adw::NavigationPage {
    let header = adw::HeaderBar::new();
    if let Some(button) = end {
        header.pack_end(button);
    }
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(content));
    adw::NavigationPage::builder().title(title).child(&toolbar).build()
}

/// Lo que trae (o ha creado) una importación. Lo que no hay no se nombra: un CSV no trae
/// checklists ni comentarios.
#[allow(clippy::too_many_arguments)]
fn counts(
    lists: u32,
    cards: u32,
    checklists: u32,
    comments: u32,
    attachments: u32,
    labels: u32,
    fields: u32,
    dependencies: u32,
) -> String {
    // Cada texto con su ngettext literal, para que xgettext lo extraiga
    let n = |text: String, n: u32| fill(&text, &[("n", &n.to_string())]);
    [
        Some(n(ngettext("{n} list", "{n} lists", lists), lists)),
        Some(n(ngettext("{n} card", "{n} cards", cards), cards)),
        (checklists > 0).then(|| n(ngettext("{n} checklist", "{n} checklists", checklists), checklists)),
        (comments > 0).then(|| n(ngettext("{n} comment", "{n} comments", comments), comments)),
        (attachments > 0).then(|| n(ngettext("{n} attachment", "{n} attachments", attachments), attachments)),
        (labels > 0).then(|| n(ngettext("{n} label", "{n} labels", labels), labels)),
        (fields > 0).then(|| n(ngettext("{n} custom field", "{n} custom fields", fields), fields)),
        (dependencies > 0).then(|| n(ngettext("{n} dependency", "{n} dependencies", dependencies), dependencies)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

/// Nombre del formato que ha reconocido el servidor.
fn format_name(source: &str) -> String {
    match source {
        "aediles_json" => gettext("Aediles export"),
        "csv" => gettext("CSV spreadsheet"),
        _ => gettext("Trello export"),
    }
}

/// Botón para elegir el fichero, con su indicador de subida y su error.
#[derive(Clone)]
struct Picker {
    button: gtk::Button,
    spinner: adw::Spinner,
    error: gtk::Label,
}

impl Picker {
    fn busy(&self, busy: bool) {
        self.button.set_sensitive(!busy);
        self.spinner.set_visible(busy);
        if busy {
            self.error.set_visible(false);
        }
    }

    fn fail(&self, message: &str) {
        self.error.set_label(message);
        self.error.set_visible(true);
    }
}

impl ImportDialog {
    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(&glib::markup_escape_text(text)));
    }

    fn discard_pending(&self) {
        if let Some(id) = self.pending.take() {
            let api = self.session.api();
            glib::spawn_future_local(async move {
                let _ = run(async move { api.discard_import(&id).await }).await;
            });
        }
    }

    // ---- 1. Elegir el fichero ----

    fn intro_page(self: &Rc<Self>, workspaces: &[aediles_core::model::Workspace]) {
        // Qué ficheros sirven y de dónde salen
        let steps = adw::PreferencesGroup::builder()
            .title(gettext("Supported Files"))
            .description(gettext("Before importing you can review the file and decide who is who."))
            .build();
        for (icon, title, text) in [
            (
                "import-symbolic",
                gettext("Trello"),
                gettext("In Trello, open the board, go to Menu → Print, export and share and choose “Export as JSON”."),
            ),
            (
                "folder-documents-symbolic",
                gettext("Aediles"),
                gettext(
                    "A board exported from Aediles, on this server or another one, with Export… in the board menu.",
                ),
            ),
            (
                "x-office-spreadsheet-symbolic",
                gettext("CSV Spreadsheet"),
                gettext(
                    "One row per card. The first row names the columns: Title (required), List, Description, Labels, Members, Start, Due and Completed. Any other column becomes a custom field.",
                ),
            ),
        ] {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&title))
                .subtitle(glib::markup_escape_text(&text))
                .subtitle_lines(0)
                .build();
            row.add_prefix(
                &gtk::Image::builder().icon_name(icon).accessible_role(gtk::AccessibleRole::Presentation).build(),
            );
            // Las instrucciones, también para el lector (no solo el título de la fila)
            row.upcast_ref::<gtk::Widget>().update_property(&[gtk::accessible::Property::Description(&text)]);
            steps.add(&row);
        }
        let names: Vec<&str> = workspaces.iter().map(|w| w.name.as_str()).collect();
        let workspace =
            adw::ComboRow::builder().title(gettext("Workspace")).model(&gtk::StringList::new(&names)).build();
        let group = adw::PreferencesGroup::new();
        group.add(&workspace);
        group.set_visible(workspaces.len() > 1);
        let choose = gtk::Button::builder()
            .label(gettext("_Choose File…"))
            .use_underline(true)
            .css_classes(["suggested-action", "pill"])
            .halign(gtk::Align::Center)
            .build();
        let spinner = adw::Spinner::builder().visible(false).build();
        let actions = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).build();
        actions.append(&choose);
        actions.append(&spinner);
        // Por qué no se pudo usar el fichero (los avisos cortarían el texto)
        let error = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["error"])
            .visible(false)
            .build();
        let bottom = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
        bottom.append(&actions);
        bottom.append(&error);
        let body = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(24).build();
        body.append(&steps);
        body.append(&group);
        body.append(&bottom);
        let content = adw::StatusPage::builder()
            .icon_name("import-symbolic")
            .title(gettext("Bring a Board"))
            .description(gettext(
                "Create a new board from a Trello or Aediles export, or from a spreadsheet saved as CSV.",
            ))
            .child(&adw::Clamp::builder().maximum_size(440).child(&body).build())
            .css_classes(["compact"])
            .build();
        let ids: Vec<String> = workspaces.iter().map(|w| w.id.clone()).collect();
        let weak = Rc::downgrade(self);
        workspace.connect_selected_notify(move |row| {
            if let (Some(view), Some(id)) = (weak.upgrade(), ids.get(row.selected() as usize)) {
                *view.workspace_id.borrow_mut() = id.clone();
            }
        });
        let weak = Rc::downgrade(self);
        choose.connect_clicked(move |button| {
            let Some(view) = weak.upgrade() else { return };
            view.choose_file(&Picker { button: button.clone(), spinner: spinner.clone(), error: error.clone() });
        });
        self.nav.add(&page(&gettext("Import a Board"), &content, None));
    }

    fn choose_file(self: &Rc<Self>, picker: &Picker) {
        // Todo lo que sirve y, aparte, cada tipo (los .json.gz que guardan algunos programas también)
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&gettext("Board exports and spreadsheets")));
        let json = gtk::FileFilter::new();
        json.set_name(Some(&gettext("Trello or Aediles export (JSON)")));
        let csv = gtk::FileFilter::new();
        csv.set_name(Some(&gettext("Spreadsheet (CSV)")));
        for (mime, suffix, kind) in [
            ("application/json", "json", &json),
            ("application/gzip", "gz", &json),
            ("text/csv", "csv", &csv),
            ("text/tab-separated-values", "tsv", &csv),
        ] {
            for f in [&filter, kind] {
                f.add_mime_type(mime);
                f.add_suffix(suffix);
            }
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        filters.append(&json);
        filters.append(&csv);
        let chooser = gtk::FileDialog::builder()
            .title(gettext("Choose the File to Import"))
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let root = self.dialog.root().and_downcast::<gtk::Window>();
        let (weak, picker) = (Rc::downgrade(self), picker.clone());
        glib::spawn_future_local(async move {
            let Ok(file) = chooser.open_future(root.as_ref()).await else { return };
            let loaded = file.load_contents_future().await;
            let Some(view) = weak.upgrade() else { return };
            let Ok((bytes, _)) = loaded else {
                picker.fail(&gettext("The file could not be read"));
                return;
            };
            if bytes.len() > MAX_BYTES {
                picker.fail(&gettext("The file is too big"));
                return;
            }
            picker.busy(true);
            let name = file
                .basename()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_default();
            let (api, workspace, bytes) = (view.session.api(), view.workspace_id.borrow().clone(), bytes.to_vec());
            // Se sube comprimido con gzip (docs/importacion.md); el nombre titula los CSV
            let result = run(async move { api.upload_import(&workspace, &name, &bytes).await }).await;
            picker.busy(false);
            match result {
                Ok(job) => {
                    *view.pending.borrow_mut() = Some(job.id.clone());
                    view.review_page(job);
                }
                Err(e) => picker.fail(&upload_error(&e, &gettext("Importing needs a connection"))),
            }
        });
    }

    // ---- 2. Revisar y asignar los miembros ----

    fn review_page(self: &Rc<Self>, job: ImportJob) {
        let preview = job.preview.clone().unwrap_or_default();
        let csv = job.source == "csv";
        let name = adw::EntryRow::builder().title(gettext("Board Name")).text(&preview.name).max_length(120).build();
        let format = adw::ActionRow::builder().title(gettext("Format")).subtitle(format_name(&job.source)).build();
        format.add_css_class("property");
        let general = adw::PreferencesGroup::builder()
            .description(fill(
                &gettext("The file contains {counts}."),
                &[(
                    "counts",
                    &counts(
                        preview.lists,
                        preview.cards,
                        preview.checklists,
                        preview.comments,
                        preview.attachments,
                        preview.labels,
                        preview.custom_fields,
                        0,
                    ),
                )],
            ))
            .build();
        general.add(&format);
        general.add(&name);

        // Miembros: cada uno de Trello con alguien del espacio de trabajo o con nadie
        let people: Vec<WorkspaceMember> = {
            let r = self.session.replica();
            let mut people: Vec<WorkspaceMember> = r
                .workspace_members
                .values()
                .filter(|m| m.workspace_id == *self.workspace_id.borrow())
                .cloned()
                .collect();
            people.sort_by_key(|m| m.user.name.to_lowercase());
            people
        };
        let mut options = vec![gettext("Nobody")];
        options.extend(people.iter().map(|m| format!("{} (@{})", m.user.name, m.user.username)));
        let members_group = adw::PreferencesGroup::builder()
            .title(gettext("Members"))
            .description(match job.source.as_str() {
                "csv" => gettext(
                    "Choose who each person named in the spreadsheet is in this workspace. Anyone without a match isn't added to the board.",
                ),
                "aediles_json" => gettext(
                    "Choose who each member of the exported board is in this workspace. Anyone without a match isn't added to the board.",
                ),
                _ => gettext(
                    "Choose who each Trello member is in this workspace. Anyone without a match isn't added to the board.",
                ),
            })
            .build();
        let mut rows: Vec<(String, adw::ComboRow)> = Vec::new();
        for member in &preview.members {
            let title = if member.name.is_empty() { &member.username } else { &member.name };
            let row = adw::ComboRow::builder()
                .title(glib::markup_escape_text(title))
                .model(&gtk::StringList::new(&options.iter().map(String::as_str).collect::<Vec<_>>()))
                .build();
            // El usuario viene del fichero importado: escapado, como el nombre. En un CSV es el
            // mismo texto que el nombre y no se repite.
            if !member.username.is_empty() && member.username != *title {
                row.set_subtitle(&glib::markup_escape_text(&format!("@{}", member.username)));
            }
            let suggested = member
                .suggested_user_id
                .as_ref()
                .and_then(|id| people.iter().position(|p| &p.user.id == id))
                .map_or(0, |i| i + 1);
            row.set_selected(u32::try_from(suggested).unwrap_or(0));
            members_group.add(&row);
            rows.push((member.id.clone(), row));
        }
        members_group.set_visible(!rows.is_empty());

        let archived = adw::SwitchRow::builder()
            .title(gettext("Include Archived Items"))
            .subtitle(fill(
                &ngettext("{n} archived card", "{n} archived cards", preview.archived_cards),
                &[("n", &preview.archived_cards.to_string())],
            ))
            .build();
        archived.set_visible(preview.archived_cards > 0);
        let comments = adw::SwitchRow::builder()
            .title(gettext("Include Comments"))
            .subtitle(gettext("Signed by you, with the original author in the text"))
            .active(true)
            .visible(!csv)
            .build();
        let options_group = adw::PreferencesGroup::new();
        match job.source.as_str() {
            "csv" => {}
            "aediles_json" => options_group
                .set_description(Some(&gettext("Links are imported; attached files aren't included in the export."))),
            _ => options_group.set_description(Some(&gettext(
                "Attachments are imported as links; files uploaded to Trello stay there.",
            ))),
        }
        options_group.add(&archived);
        options_group.add(&comments);
        options_group.set_visible(!csv || preview.archived_cards > 0);

        let prefs = adw::PreferencesPage::new();
        prefs.add(&general);
        prefs.add(&members_group);
        prefs.add(&options_group);
        let start = gtk::Button::builder()
            .label(gettext("_Import"))
            .use_underline(true)
            .css_classes(["suggested-action"])
            .build();
        self.nav.push(&page(&gettext("Review"), &prefs, Some(&start)));

        let (weak, id, people) = (Rc::downgrade(self), job.id, Rc::new(people));
        start.connect_clicked(move |button| {
            let Some(view) = weak.upgrade() else { return };
            let mut members = Map::new();
            for (trello_id, row) in &rows {
                let user =
                    (row.selected() as usize).checked_sub(1).and_then(|i| people.get(i)).map(|m| m.user.id.clone());
                members.insert(trello_id.clone(), json!(user));
            }
            let title = name.text().trim().to_owned();
            let body = json!({
                "name": if title.is_empty() { preview.name.clone() } else { title },
                "members": Value::Object(members),
                "archived": archived.is_active(),
                "comments": comments.is_active(),
            });
            button.set_sensitive(false);
            let (api, id, button) = (view.session.api(), id.clone(), button.clone());
            glib::spawn_future_local(async move {
                let result = run(async move { api.start_import(&id, &body).await }).await;
                button.set_sensitive(true);
                match result {
                    Ok(job) => {
                        view.pending.take();
                        view.progress(job);
                    }
                    Err(e) if e.is_transient() => view.toast(&gettext("Importing needs a connection")),
                    Err(e) => view.toast(&e.to_string()),
                }
            });
        });
    }

    // ---- 3. Progreso e informe ----

    fn progress(self: &Rc<Self>, job: ImportJob) {
        let status = adw::StatusPage::builder().title(gettext("Importing the Board…")).build();
        status.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&status))));
        let nav_page = page(&gettext("Importing"), &status, None);
        nav_page.set_can_pop(false);
        self.nav.push(&nav_page);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut job = job;
            // Se consulta cada segundo y medio mientras está en cola o en marcha
            while job.is_running() {
                glib::timeout_future(Duration::from_millis(1500)).await;
                let Some(view) = weak.upgrade() else { return };
                let (api, id) = (view.session.api(), job.id.clone());
                if let Ok(current) = run(async move { api.import_status(&id).await }).await {
                    job = current;
                }
            }
            if let Some(view) = weak.upgrade() {
                nav_page.set_title(&gettext("Import a Board"));
                view.finished(&status, job);
            }
        });
    }

    fn finished(self: &Rc<Self>, status: &adw::StatusPage, job: ImportJob) {
        status.set_paintable(None::<&gtk::gdk::Paintable>);
        match job.result {
            Some(result) => {
                status.set_icon_name(Some("object-select-symbolic"));
                status.set_title(&gettext("Board Imported"));
                let mut description = counts(
                    result.lists,
                    result.cards,
                    result.checklists,
                    result.comments,
                    result.attachments,
                    result.labels,
                    result.custom_fields,
                    result.dependencies,
                );
                if !result.warnings.is_empty() {
                    description.push_str("\n\n");
                    description.push_str(&result.warnings.join("\n"));
                }
                status.set_description(Some(&glib::markup_escape_text(&description)));
                let open = gtk::Button::builder()
                    .label(gettext("_Open Board"))
                    .use_underline(true)
                    .css_classes(["suggested-action", "pill"])
                    .halign(gtk::Align::Center)
                    .build();
                status.set_child(Some(&open));
                // El tablero nuevo llega por la sincronización
                self.session.sync();
                let (weak, board) = (Rc::downgrade(self), result.board_id);
                open.connect_clicked(move |button| {
                    let Some(view) = weak.upgrade() else { return };
                    // Se descarga ya para abrirlo aunque la sincronización no haya llegado
                    button.set_sensitive(false);
                    let (board, button) = (board.clone(), button.clone());
                    glib::spawn_future_local(async move {
                        let loaded = view.session.load_board(&board).await;
                        button.set_sensitive(true);
                        match loaded {
                            Ok(()) => {
                                view.dialog.close();
                                open_board(&board);
                            }
                            Err(e) => view.toast(&e.to_string()),
                        }
                    });
                });
            }
            None => {
                status.set_icon_name(Some("dialog-error-symbolic"));
                status.set_title(&gettext("The Board Couldn't Be Imported"));
                status.set_description(Some(&glib::markup_escape_text(&job.error.unwrap_or_default())));
            }
        }
    }
}
