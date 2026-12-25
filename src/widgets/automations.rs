//! Automatizaciones del tablero (docs/automatizaciones.md): gestión básica. Se ven las reglas
//! con su resumen (ya traducido por la API) y su última ejecución, se activan, desactivan y
//! borran, y se consulta su registro. Para crearlas o editarlas se abre la web. Los botones
//! (docs/automatizaciones.md#botones) se pulsan desde el detalle de la tarjeta o el menú del
//! tablero con [`press`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::model::{Automation, AutomationRun};
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::i18n::{fill, relative};
use crate::runtime::run;
use crate::session::Session;
use crate::widgets::dialogs;

struct AutomationsDialog {
    dialog: adw::Dialog,
    nav: adw::NavigationView,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    group: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
    session: Session,
    board_id: String,
    can_manage: bool,
}

/// Pulsa un botón (con conexión) y avisa de en cuántas tarjetas se ha aplicado.
pub fn press(session: &Session, automation_id: &str, card_id: Option<&str>) {
    let (session, api) = (session.clone(), session.api());
    let (id, card) = (automation_id.to_owned(), card_id.map(str::to_owned));
    glib::spawn_future_local(async move {
        match run(async move { api.press_automation(&id, card.as_deref()).await }).await {
            Ok(runs) => {
                let n = u32::try_from(runs).unwrap_or(u32::MAX);
                crate::window::toast(&fill(
                    &gettextrs::ngettext("Done on {n} card", "Done on {n} cards", n),
                    &[("n", &runs.to_string())],
                ));
                // Lo que ha cambiado llega por el tiempo real; se pide por si acaso
                session.sync();
            }
            Err(e) if e.is_transient() => crate::window::toast(&gettext("Buttons need a connection")),
            Err(e) => crate::window::toast(&e.to_string()),
        }
    });
}

pub fn manage(session: &Session, board_id: &str, can_manage: bool, parent: &impl IsA<gtk::Widget>) {
    let web = session.config().and_then(|c| c.web_url).filter(|u| !u.is_empty());
    let nav = adw::NavigationView::new();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&nav));
    let dialog = adw::Dialog::builder()
        .title(gettext("Automations"))
        .content_width(560)
        .content_height(620)
        .child(&toasts)
        .build();

    let group = adw::PreferencesGroup::builder()
        .description(gettext("Rules that do tasks on their own on this board."))
        .build();
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let empty = adw::StatusPage::builder()
        .icon_name("automation-symbolic")
        .title(gettext("No Automations"))
        .description(gettext(
            "For example: when a card arrives in “Done”, complete it and archive it. Rules are created on the web.",
        ))
        .build();
    let failed = adw::StatusPage::builder()
        .icon_name("network-offline-symbolic")
        .title(gettext("Automations Couldn't Be Loaded"))
        .description(gettext("Automations need a connection."))
        .build();
    let retry = gtk::Button::builder()
        .label(gettext("_Retry"))
        .use_underline(true)
        .halign(gtk::Align::Center)
        .css_classes(["pill"])
        .build();
    failed.set_child(Some(&retry));
    let spinner = adw::Spinner::builder().width_request(32).height_request(32).halign(gtk::Align::Center).build();
    let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
    stack.add_named(&spinner, Some("loading"));
    stack.add_named(&page, Some("list"));
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&failed, Some("failed"));

    // Crear y editar, en la web (en la cabecera y en el estado vacío)
    let header = adw::HeaderBar::new();
    if let Some(url) = &web {
        let target = format!("{url}/b/{board_id}?automations");
        let open = gtk::Button::builder()
            .icon_name("adw-external-link-symbolic")
            .tooltip_text(gettext("Create and Edit on the Web"))
            .build();
        let launch = {
            let dialog = dialog.downgrade();
            move || {
                let window = dialog.upgrade().and_then(|d| d.root()).and_downcast::<gtk::Window>();
                gtk::UriLauncher::new(&target).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
            }
        };
        let l = launch.clone();
        open.connect_clicked(move |_| l());
        header.pack_start(&open);
        let pill = gtk::Button::builder()
            .label(gettext("_Open on the Web"))
            .use_underline(true)
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        pill.connect_clicked(move |_| launch());
        empty.set_child(Some(&pill));
    }
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    nav.add(&adw::NavigationPage::builder().title(gettext("Automations")).tag("list").child(&toolbar).build());

    let view = Rc::new(AutomationsDialog {
        dialog,
        nav,
        toasts,
        stack,
        group,
        rows: RefCell::default(),
        session: session.clone(),
        board_id: board_id.to_owned(),
        can_manage,
    });
    let weak = Rc::downgrade(&view);
    retry.connect_clicked(move |_| {
        if let Some(view) = weak.upgrade() {
            view.load();
        }
    });
    view.load();
    let keep = RefCell::new(Some(view.clone()));
    view.dialog.connect_closed(move |_| drop(keep.borrow_mut().take()));
    view.dialog.present(Some(parent));
}

/// «a, b y c», con la conjunción del idioma.
fn join_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => fill(&gettext("{items} and {last}"), &[("items", &rest.join(", ")), ("last", last)]),
    }
}

/// «Cuando…, si…: hacer esto y aquello.»
fn sentence(rule: &Automation) -> String {
    let actions = join_list(&rule.summary.actions);
    if rule.summary.conditions.is_empty() {
        fill(&gettext("{trigger}: {actions}."), &[("trigger", &rule.summary.trigger), ("actions", &actions)])
    } else {
        fill(
            &gettext("{trigger}, if {conditions}: {actions}."),
            &[
                ("trigger", &rule.summary.trigger),
                ("conditions", &join_list(&rule.summary.conditions)),
                ("actions", &actions),
            ],
        )
    }
}

fn status_name(status: &str) -> String {
    match status {
        "done" => gettext("Done"),
        "failed" => gettext("Failed"),
        "throttled" => gettext("Held back"),
        _ => gettext("Running"),
    }
}

fn status_icon(status: &str) -> &'static str {
    match status {
        "done" => "object-select-symbolic",
        "failed" => "dialog-warning-symbolic",
        "throttled" => "media-playback-pause-symbolic",
        _ => "automation-symbolic",
    }
}

/// «Hecha · hace 5 minutos · motivo».
fn run_line(run: &AutomationRun) -> String {
    let mut parts = vec![status_name(&run.status), relative(run.started_at.as_deref())];
    parts.extend(run.error.clone());
    parts.retain(|p| !p.is_empty());
    parts.join(" · ")
}

impl AutomationsDialog {
    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(&glib::markup_escape_text(text)));
    }

    fn load(self: &Rc<Self>) {
        self.stack.set_visible_child_name("loading");
        let (api, board, weak) = (self.session.api(), self.board_id.clone(), Rc::downgrade(self));
        glib::spawn_future_local(async move {
            let result = run(async move { api.automations(&board).await }).await;
            let Some(view) = weak.upgrade() else { return };
            match result {
                Ok(rules) => view.show(&rules),
                Err(_) => view.stack.set_visible_child_name("failed"),
            }
        });
    }

    fn show(self: &Rc<Self>, rules: &[Automation]) {
        for row in self.rows.borrow_mut().drain(..) {
            self.group.remove(&row);
        }
        self.stack.set_visible_child_name(if rules.is_empty() { "empty" } else { "list" });
        for rule in rules {
            let row = self.rule_row(rule);
            self.group.add(&row);
            self.rows.borrow_mut().push(row);
        }
        if !self.can_manage && !rules.is_empty() {
            self.group.set_description(Some(&gettext("Only board admins can turn rules on or off and delete them.")));
        }
    }

    fn rule_row(self: &Rc<Self>, rule: &Automation) -> adw::ActionRow {
        let last = rule.last_run.as_ref().map_or_else(|| gettext("It hasn't run yet"), run_line);
        let subtitle = |enabled: bool| {
            let state = if enabled { last.clone() } else { format!("{} · {last}", gettext("Off")) };
            glib::markup_escape_text(&format!("{}\n{state}", sentence(rule))).to_string()
        };
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&rule.name))
            .subtitle(subtitle(rule.enabled))
            .subtitle_lines(0)
            .activatable(true)
            .build();
        if self.can_manage {
            let switch = gtk::Switch::builder()
                .active(rule.enabled)
                .valign(gtk::Align::Center)
                .tooltip_text(gettext("Turn On or Off"))
                .build();
            switch.update_property(&[gtk::accessible::Property::Label(&fill(
                &gettext("Turn on “{name}”"),
                &[("name", &rule.name)],
            ))]);
            // Al momento; si la API no lo acepta, vuelve atrás
            let reverting = Rc::new(Cell::new(false));
            let subtitles = Rc::new((subtitle(true), subtitle(false)));
            // La fila, débil: el interruptor va dentro de ella y la sujetaría para siempre
            let (weak, id, r) = (Rc::downgrade(self), rule.id.clone(), row.downgrade());
            switch.connect_active_notify(move |switch| {
                if reverting.get() {
                    return;
                }
                let (Some(view), Some(r)) = (weak.upgrade(), r.upgrade()) else { return };
                let enabled = switch.is_active();
                r.set_subtitle(if enabled { &subtitles.0 } else { &subtitles.1 });
                let (api, id, switch, reverting, r, subtitles) =
                    (view.session.api(), id.clone(), switch.clone(), reverting.clone(), r.clone(), subtitles.clone());
                glib::spawn_future_local(async move {
                    if let Err(e) = run(async move { api.set_automation_enabled(&id, enabled).await }).await {
                        reverting.set(true);
                        switch.set_active(!enabled);
                        r.set_subtitle(if enabled { &subtitles.1 } else { &subtitles.0 });
                        reverting.set(false);
                        view.toast(&if e.is_transient() {
                            gettext("Automations need a connection.")
                        } else {
                            e.to_string()
                        });
                    }
                });
            });
            row.add_suffix(&switch);

            let delete = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text(gettext("Delete Rule"))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let (weak, id, name) = (Rc::downgrade(self), rule.id.clone(), rule.name.clone());
            delete.connect_clicked(move |_| {
                let Some(view) = weak.upgrade() else { return };
                let (w, id) = (Rc::downgrade(&view), id.clone());
                dialogs::confirm(
                    &view.dialog,
                    &gettext("Delete Rule?"),
                    &fill(&gettext("“{name}” will stop running and its log will be deleted."), &[("name", &name)]),
                    &gettext("_Delete"),
                    move || {
                        let Some(view) = w.upgrade() else { return };
                        let (api, id) = (view.session.api(), id.clone());
                        glib::spawn_future_local(async move {
                            match run(async move { api.delete_automation(&id).await }).await {
                                Ok(()) => {
                                    view.toast(&gettext("Rule deleted"));
                                    view.load();
                                }
                                Err(e) if e.is_transient() => view.toast(&gettext("Automations need a connection.")),
                                Err(e) => view.toast(&e.to_string()),
                            }
                        });
                    },
                );
            });
            row.add_suffix(&delete);
        }
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let (weak, rule) = (Rc::downgrade(self), rule.clone());
        row.connect_activated(move |_| {
            if let Some(view) = weak.upgrade() {
                view.runs_page(&rule);
            }
        });
        row
    }

    /// Registro de una regla: sus últimas 50 ejecuciones.
    fn runs_page(self: &Rc<Self>, rule: &Automation) {
        let group = adw::PreferencesGroup::builder()
            .title(gettext("Last Runs"))
            .description(glib::markup_escape_text(&sentence(rule)))
            .build();
        let page = adw::PreferencesPage::new();
        page.add(&group);
        let spinner = adw::Spinner::builder().width_request(32).height_request(32).halign(gtk::Align::Center).build();
        let stack = gtk::Stack::new();
        stack.add_named(&spinner, Some("loading"));
        stack.add_named(&page, Some("list"));
        stack.add_named(
            &adw::StatusPage::builder().icon_name("automation-symbolic").title(gettext("It Hasn't Run Yet")).build(),
            Some("empty"),
        );
        stack.add_named(
            &adw::StatusPage::builder()
                .icon_name("network-offline-symbolic")
                .title(gettext("The Log Couldn't Be Loaded"))
                .description(gettext("Automations need a connection."))
                .build(),
            Some("failed"),
        );
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&stack));
        self.nav.push(&adw::NavigationPage::builder().title(rule.name.clone()).child(&toolbar).build());

        let (api, id) = (self.session.api(), rule.id.clone());
        glib::spawn_future_local(async move {
            match run(async move { api.automation_runs(&id).await }).await {
                Ok(runs) if runs.is_empty() => stack.set_visible_child_name("empty"),
                Ok(runs) => {
                    for entry in &runs {
                        let title = entry
                            .card
                            .as_ref()
                            .map_or_else(|| gettext("Card no longer on the board"), |c| c.title.clone());
                        let row = adw::ActionRow::builder()
                            .title(glib::markup_escape_text(&title))
                            .subtitle(glib::markup_escape_text(&run_line(entry)))
                            .subtitle_lines(0)
                            .build();
                        let icon = gtk::Image::from_icon_name(status_icon(&entry.status));
                        match entry.status.as_str() {
                            "done" => icon.add_css_class("success"),
                            "failed" => icon.add_css_class("error"),
                            "throttled" => icon.add_css_class("warning"),
                            _ => {}
                        }
                        row.add_prefix(&icon);
                        group.add(&row);
                    }
                    stack.set_visible_child_name("list");
                }
                Err(_) => stack.set_visible_child_name("failed"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_lists_with_the_conjunction() {
        let items = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(join_list(&items(&[])), "");
        assert_eq!(join_list(&items(&["a"])), "a");
        assert_eq!(join_list(&items(&["a", "b", "c"])), "a, b and c");
    }
}
