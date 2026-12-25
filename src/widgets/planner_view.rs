//! Planificador: agenda de dos semanas y vista de mes con las tarjetas con fecha de todos los
//! tableros y de la bandeja (docs/planificador.md). Se calcula con la réplica, así que
//! funciona sin conexión y se actualiza con cada cambio.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::jiff::civil::{Date, Weekday};
use aediles_core::jiff::tz::TimeZone;
use aediles_core::jiff::{Span, ZonedDateTime};
use aediles_core::planner::{self, PlannerCard, PlannerFilter};
use gettextrs::{gettext, ngettext, pgettext};
use gtk::{gio, glib};

use crate::application::{language, settings};
use crate::backgrounds::swatch_class;
use crate::i18n::{fill, short_date, time_of_day};
use crate::session::{Event, Session};
use crate::widgets::card_dialog;
use crate::widgets::common::{offline_banner, outdated_banner, status_page};

const AGENDA_DAYS: i16 = 14;
const MONTH_CHIPS: usize = 3;
const AGENDA_WIDTH: i32 = 720;
const MONTH_WIDTH: i32 = 1100;

type PlannerAction = (&'static str, fn(&Rc<PlannerView>));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Agenda,
    Month,
}

pub struct PlannerView {
    pub widget: adw::ToolbarView,
    session: Session,
    mode: Cell<Mode>,
    /// Primer día de la agenda o primer día del mes mostrado.
    anchor: Cell<Date>,
    filter: Cell<PlannerFilter>,
    /// Ventana estrecha: el mes muestra cuántas tarjetas hay en vez de sus títulos.
    compact: Cell<bool>,
    toggle: adw::ToggleGroup,
    top_clamp: adw::Clamp,
    title: gtk::Label,
    stack: gtk::Stack,
    agenda: gtk::Box,
    month: gtk::Grid,
    signature: RefCell<String>,
    listener: Cell<u64>,
}

impl Drop for PlannerView {
    fn drop(&mut self) {
        self.session.disconnect(self.listener.get());
    }
}

fn today() -> Date {
    ZonedDateTime::now().date()
}

fn first_of_month(date: Date) -> Date {
    date.first_of_month()
}

fn add_days(date: Date, days: i64) -> Date {
    date.checked_add(Span::new().days(days)).unwrap_or(date)
}

fn add_months(date: Date, months: i32) -> Date {
    date.checked_add(Span::new().months(months)).map_or(date, first_of_month)
}

/// Primer día de la semana: lunes, salvo en el inglés de EE. UU.
fn first_weekday() -> Weekday {
    if language() == "es" {
        return Weekday::Monday;
    }
    let locale = ["LC_ALL", "LC_TIME", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()));
    // Windows no usa esas variables: el idioma que ha tomado GLib del sistema
    let locale = locale.or_else(|| glib::language_names().first().filter(|_| cfg!(windows)).map(|n| n.to_string()));
    if locale.is_some_and(|l| l.starts_with("en_US")) { Weekday::Sunday } else { Weekday::Monday }
}

fn to_glib(date: Date) -> Option<glib::DateTime> {
    glib::DateTime::from_local(i32::from(date.year()), i32::from(date.month()), i32::from(date.day()), 0, 0, 0.0).ok()
}

/// Fecha con un formato de strftime traducible; la primera letra, en mayúscula (encabezados).
fn format_date(date: Date, format: &str) -> String {
    // `%e` rellena con un espacio los días de una cifra: se dejan espacios sencillos
    let text = to_glib(date)
        .and_then(|d| d.format(format).ok())
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn day_title(date: Date) -> String {
    let today = today();
    if date == today {
        gettext("Today")
    } else if date == add_days(today, 1) {
        gettext("Tomorrow")
    } else {
        // Translators: day heading in the planner, see `man strftime`. For example "%A, %e %B".
        format_date(date, &gettext("%A, %B %e"))
    }
}

fn full_day(date: Date) -> String {
    // Translators: full date for screen readers, see `man strftime`. For example "%A, %e %B %Y".
    format_date(date, &gettext("%A, %B %e, %Y"))
}

fn date_key(date: Date) -> String {
    date.to_string()
}

impl PlannerView {
    pub fn new(session: &Session) -> Rc<PlannerView> {
        let toggle = adw::ToggleGroup::new();
        toggle.add(adw::Toggle::builder().name("agenda").label(gettext("_Agenda")).use_underline(true).build());
        toggle.add(adw::Toggle::builder().name("month").label(gettext("_Month")).use_underline(true).build());
        toggle.set_active_name(Some("agenda"));

        let header = adw::HeaderBar::builder().title_widget(&toggle).build();
        let options = gio::Menu::new();
        options.append(Some(&gettext("Only _My Cards")), Some("planner.mine"));
        options.append(Some(&gettext("Show _Completed")), Some("planner.completed"));
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("view-more-symbolic")
                .menu_model(&options)
                .tooltip_text(gettext("Planner Options"))
                .build(),
        );
        header.pack_end(
            &gtk::Button::builder()
                .icon_name("system-search-symbolic")
                .tooltip_text(gettext("Search"))
                .action_name("win.search")
                .build(),
        );

        // Fila con el intervalo y la navegación
        let title = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .accessible_role(gtk::AccessibleRole::Heading)
            .css_classes(["title-2"])
            .build();
        let previous = gtk::Button::builder()
            .icon_name("go-previous-symbolic")
            .tooltip_text(gettext("Previous"))
            .action_name("planner.previous")
            .css_classes(["flat", "circular"])
            .build();
        let next = gtk::Button::builder()
            .icon_name("go-next-symbolic")
            .tooltip_text(gettext("Next"))
            .action_name("planner.next")
            .css_classes(["flat", "circular"])
            .build();
        let today_button =
            gtk::Button::builder().label(gettext("_Today")).use_underline(true).action_name("planner.today").build();
        let navigation = gtk::Box::builder().spacing(6).valign(gtk::Align::Center).build();
        navigation.append(&previous);
        navigation.append(&today_button);
        navigation.append(&next);
        let top = gtk::Box::builder().spacing(12).margin_start(12).margin_end(12).margin_top(12).build();
        top.append(&title);
        top.append(&navigation);

        let agenda = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(12)
            .margin_bottom(18)
            .margin_start(12)
            .margin_end(12)
            .build();
        let agenda_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&adw::Clamp::builder().maximum_size(AGENDA_WIDTH).child(&agenda).build())
            .build();

        let month = gtk::Grid::builder().column_homogeneous(true).valign(gtk::Align::Start).hexpand(true).build();
        month.add_css_class("planner-month");
        let month_box = gtk::Box::builder().margin_top(12).margin_bottom(18).margin_start(12).margin_end(12).build();
        month_box.append(&month);
        let month_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&adw::Clamp::builder().maximum_size(MONTH_WIDTH).child(&month_box).build())
            .build();

        let empty = status_page(
            "x-office-calendar-symbolic",
            &gettext("Nothing Scheduled"),
            Some(&gettext("Give your cards a due date to see them here.")),
            None,
        );
        let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        stack.add_named(&agenda_scroller, Some("agenda"));
        stack.add_named(&month_scroller, Some("month"));
        stack.add_named(&empty, Some("empty"));

        let top_clamp = adw::Clamp::builder().maximum_size(AGENDA_WIDTH).child(&top).build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&top_clamp);
        content.append(&stack);
        // Punto de ruptura propio: con poco ancho, el mes muestra cuántas tarjetas hay cada día
        let bin = adw::BreakpointBin::builder().child(&content).width_request(300).height_request(240).build();
        let breakpoint = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 600sp").expect("valid breakpoint condition"),
        );
        bin.add_breakpoint(breakpoint.clone());

        let widget = adw::ToolbarView::new();
        widget.add_top_bar(&header);
        widget.add_top_bar(&offline_banner(session));
        widget.add_top_bar(&outdated_banner(session));
        widget.set_content(Some(&bin));

        let s = settings();
        let view = Rc::new(PlannerView {
            widget,
            session: session.clone(),
            mode: Cell::new(Mode::Agenda),
            anchor: Cell::new(today()),
            filter: Cell::new(PlannerFilter {
                mine: s.boolean("planner-mine"),
                completed: s.boolean("planner-completed"),
            }),
            compact: Cell::new(false),
            toggle,
            top_clamp,
            title,
            stack,
            agenda,
            month,
            signature: RefCell::new(String::new()),
            listener: Cell::new(0),
        });
        view.setup_actions();

        let weak = Rc::downgrade(&view);
        view.toggle.connect_active_name_notify(move |toggle| {
            let Some(view) = weak.upgrade() else { return };
            let mode = if toggle.active_name().as_deref() == Some("month") { Mode::Month } else { Mode::Agenda };
            if mode != view.mode.get() {
                view.set_mode(mode, None);
            }
        });
        for (signal_apply, compact) in [(true, true), (false, false)] {
            let weak = Rc::downgrade(&view);
            let handler = move |_: &adw::Breakpoint| {
                if let Some(view) = weak.upgrade() {
                    view.compact.set(compact);
                    view.refresh();
                }
            };
            if signal_apply {
                breakpoint.connect_apply(handler);
            } else {
                breakpoint.connect_unapply(handler);
            }
        }

        let weak = Rc::downgrade(&view);
        let id = session.connect(move |_, event| {
            if let (Some(view), Event::Changed(changes)) = (weak.upgrade(), event)
                && (changes.structure || changes.inbox || !changes.cards.is_empty() || !changes.boards.is_empty())
            {
                view.refresh();
            }
        });
        view.listener.set(id);
        view.refresh();
        view
    }

    fn setup_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let simple: [PlannerAction; 3] = [
            ("previous", |v| v.step(-1)),
            ("next", |v| v.step(1)),
            ("today", |v| {
                let mode = v.mode.get();
                v.set_mode(mode, None);
            }),
        ];
        for (name, handler) in simple {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    handler(&view);
                }
            });
            group.add_action(&action);
        }
        let filter = self.filter.get();
        for (name, initial) in [("mine", filter.mine), ("completed", filter.completed)] {
            let action = gio::SimpleAction::new_stateful(name, None, &initial.to_variant());
            let weak = Rc::downgrade(self);
            action.connect_activate(move |action, _| {
                let Some(view) = weak.upgrade() else { return };
                let value = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
                action.set_state(&value.to_variant());
                let mut filter = view.filter.get();
                if name == "mine" {
                    filter.mine = value;
                } else {
                    filter.completed = value;
                }
                view.filter.set(filter);
                let _ = settings().set_boolean(&format!("planner-{name}"), value);
                view.refresh();
            });
            group.add_action(&action);
        }
        let show_day = gio::SimpleAction::new("show-day", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        show_day.connect_activate(move |_, param| {
            if let (Some(view), Some(date)) =
                (weak.upgrade(), param.and_then(|p| p.get::<String>()).and_then(|s| s.parse::<Date>().ok()))
            {
                view.set_mode(Mode::Agenda, Some(date));
            }
        });
        group.add_action(&show_day);
        let open = gio::SimpleAction::new("open", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        open.connect_activate(move |_, param| {
            if let (Some(view), Some(id)) = (weak.upgrade(), param.and_then(|p| p.get::<String>())) {
                card_dialog::present(&view.session, &id, &view.widget);
            }
        });
        group.add_action(&open);
        self.widget.insert_action_group("planner", Some(&group));
    }

    /// Cambia de vista: la agenda empieza en `date` (hoy por defecto) y el mes, en el mes del día visible.
    fn set_mode(self: &Rc<Self>, mode: Mode, date: Option<Date>) {
        let anchor = match mode {
            Mode::Agenda => date.unwrap_or_else(today),
            Mode::Month if self.mode.get() == Mode::Month => first_of_month(today()),
            Mode::Month => first_of_month(self.anchor.get()),
        };
        self.anchor.set(anchor);
        self.mode.set(mode);
        let name = if mode == Mode::Month { "month" } else { "agenda" };
        if self.toggle.active_name().as_deref() != Some(name) {
            self.toggle.set_active_name(Some(name));
        }
        self.refresh();
    }

    fn step(self: &Rc<Self>, direction: i32) {
        let anchor = self.anchor.get();
        self.anchor.set(match self.mode.get() {
            Mode::Agenda => add_days(anchor, i64::from(direction) * i64::from(AGENDA_DAYS)),
            Mode::Month => add_months(anchor, direction),
        });
        self.refresh();
    }

    fn refresh(self: &Rc<Self>) {
        let cards = self.session.replica().planner(self.filter.get(), &TimeZone::system());
        let signature = format!(
            "{:?}|{}|{:?}|{}|{}|{}",
            self.mode.get(),
            self.anchor.get(),
            self.filter.get(),
            self.compact.get(),
            today(),
            serde_json::to_string(&cards.iter().map(|c| (&c.card, c.at.to_string())).collect::<Vec<_>>())
                .unwrap_or_default()
        );
        if *self.signature.borrow() == signature {
            return;
        }
        *self.signature.borrow_mut() = signature;
        match self.mode.get() {
            Mode::Agenda => {
                self.top_clamp.set_maximum_size(AGENDA_WIDTH);
                self.show_agenda(&cards);
            }
            Mode::Month => {
                self.top_clamp.set_maximum_size(MONTH_WIDTH);
                self.show_month(&cards);
            }
        }
    }

    fn where_is(&self, card: &PlannerCard) -> String {
        if card.card.inbox {
            return gettext("Inbox");
        }
        let r = self.session.replica();
        let board = card.card.board_id.as_deref().and_then(|id| r.boards.get(id)).map(|b| b.name.clone());
        let list = card.card.list_id.as_deref().and_then(|id| r.lists.get(id)).map(|l| l.name.clone());
        [board, list].into_iter().flatten().collect::<Vec<_>>().join(" › ")
    }

    fn board_class(&self, card: &PlannerCard) -> Option<String> {
        let r = self.session.replica();
        card.card.board_id.as_deref().and_then(|id| r.boards.get(id)).map(|b| swatch_class(&b.background))
    }

    // ---- Agenda --------------------------------------------------------------------------------

    fn show_agenda(self: &Rc<Self>, cards: &[PlannerCard]) {
        let from = self.anchor.get();
        let last = add_days(from, i64::from(AGENDA_DAYS) - 1);
        // Translators: a range of two dates, for example "Dec 5 – Dec 18".
        self.title.set_label(&fill(
            &gettext("{start} – {end}"),
            &[
                ("start", &to_glib(from).map(|d| short_date(&d)).unwrap_or_default()),
                ("end", &to_glib(last).map(|d| short_date(&d)).unwrap_or_default()),
            ],
        ));
        let agenda = planner::agenda(cards, from, AGENDA_DAYS, today());
        while let Some(child) = self.agenda.first_child() {
            self.agenda.remove(&child);
        }
        if agenda.is_empty() {
            self.stack.set_visible_child_name("empty");
            return;
        }
        if !agenda.overdue.is_empty() {
            self.add_section(&pgettext("planner section", "Overdue"), true, &agenda.overdue, from);
        }
        for (date, day) in &agenda.days {
            self.add_section(&day_title(*date), false, day, from);
        }
        self.stack.set_visible_child_name("agenda");
    }

    fn add_section(&self, title: &str, overdue: bool, cards: &[PlannerCard], from: Date) {
        let heading = gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .accessible_role(gtk::AccessibleRole::Heading)
            .css_classes(["heading"])
            .build();
        if overdue {
            heading.add_css_class("error");
        }
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list");
        list.update_property(&[gtk::accessible::Property::Label(title)]);
        for card in cards {
            list.append(&self.agenda_row(card, from));
        }
        let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
        section.append(&heading);
        section.append(&list);
        self.agenda.append(&section);
    }

    fn agenda_row(&self, card: &PlannerCard, from: Date) -> adw::ActionRow {
        let completed = card.card.is_completed();
        let title = glib::markup_escape_text(&card.card.title);
        let row = adw::ActionRow::builder()
            .title(if completed { format!("<s>{title}</s>") } else { title.to_string() })
            .subtitle(glib::markup_escape_text(&self.where_is(card)))
            .activatable(true)
            .action_name("planner.open")
            .action_target(&card.card.id.to_variant())
            .build();
        if completed {
            let icon = gtk::Image::from_icon_name("emblem-ok-symbolic");
            icon.add_css_class("success");
            icon.update_property(&[gtk::accessible::Property::Label(&gettext("Completed"))]);
            row.add_prefix(&icon);
        } else if card.card.inbox {
            row.add_prefix(&gtk::Image::from_icon_name("inbox-symbolic"));
        } else if let Some(class) = self.board_class(card) {
            let swatch = gtk::Box::builder().width_request(16).height_request(16).valign(gtk::Align::Center).build();
            swatch.add_css_class(&class);
            swatch.add_css_class("sidebar-swatch");
            row.add_prefix(&swatch);
        }
        if card.starts_only() {
            let tag = gtk::Label::builder().label(gettext("Starts")).valign(gtk::Align::Center).build();
            tag.add_css_class("planner-tag");
            row.add_suffix(&tag);
        }
        let local = glib::DateTime::from_unix_utc(card.at.as_second()).and_then(|d| d.to_local()).ok();
        if let Some(time) = local {
            let text = if card.is_overdue(from) {
                short_date(&time)
            } else if time.hour() != 0 || time.minute() != 0 {
                time_of_day(&time)
            } else {
                String::new()
            };
            if !text.is_empty() {
                let label = gtk::Label::builder().label(&text).valign(gtk::Align::Center).build();
                label.add_css_class("numeric");
                label.add_css_class(if card.is_overdue(from) { "error" } else { "dimmed" });
                row.add_suffix(&label);
            }
        }
        row
    }

    // ---- Mes -----------------------------------------------------------------------------------

    fn show_month(self: &Rc<Self>, cards: &[PlannerCard]) {
        let first = self.anchor.get();
        // Translators: month heading in the planner, see `man strftime`. For example "%B de %Y".
        self.title.set_label(&format_date(first, &gettext("%B %Y")));
        while let Some(child) = self.month.first_child() {
            self.month.remove(&child);
        }
        if self.compact.get() {
            self.month.add_css_class("compact");
        } else {
            self.month.remove_css_class("compact");
        }
        let days = planner::month_grid(first.year(), first.month(), first_weekday());
        for (column, date) in (0..).zip(days.iter().take(7)) {
            let name = gtk::Label::builder().label(format_date(*date, "%a")).build();
            name.add_css_class("caption-heading");
            name.add_css_class("dimmed");
            name.add_css_class("planner-weekday");
            self.month.attach(&name, column, 0, 1, 1);
        }
        let today = today();
        for (index, date) in (0..).zip(days.iter()) {
            let day: Vec<&PlannerCard> = cards.iter().filter(|c| c.date == *date).collect();
            let cell = self.month_cell(*date, date.month() == first.month(), *date == today, &day);
            self.month.attach(&cell, index % 7, 1 + index / 7, 1, 1);
        }
        self.stack.set_visible_child_name("month");
    }

    fn month_cell(&self, date: Date, in_month: bool, is_today: bool, cards: &[&PlannerCard]) -> gtk::Box {
        let cell = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).build();
        cell.add_css_class("planner-day");
        if !in_month {
            cell.add_css_class("other-month");
        }
        let number = gtk::Button::builder()
            .label(date.day().to_string())
            .halign(if self.compact.get() { gtk::Align::Center } else { gtk::Align::Start })
            .action_name("planner.show-day")
            .action_target(&date_key(date).to_variant())
            .css_classes(["flat", "planner-number"])
            .build();
        if is_today {
            number.add_css_class("today");
        }
        number.update_property(&[gtk::accessible::Property::Label(&fill(
            &gettext("Show the agenda for {day}"),
            &[("day", &full_day(date))],
        ))]);
        cell.append(&number);
        if cards.is_empty() {
            return cell;
        }
        if self.compact.get() {
            let count = gtk::Label::builder().label(cards.len().to_string()).halign(gtk::Align::Center).build();
            count.add_css_class("planner-count");
            count.update_property(&[gtk::accessible::Property::Label(&fill(
                &ngettext("{n} card", "{n} cards", u32::try_from(cards.len()).unwrap_or(u32::MAX)),
                &[("n", &cards.len().to_string())],
            ))]);
            cell.append(&count);
            return cell;
        }
        for card in cards.iter().take(MONTH_CHIPS) {
            cell.append(&self.chip(card));
        }
        if cards.len() > MONTH_CHIPS {
            let rest = cards.len() - MONTH_CHIPS;
            let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
            list.add_css_class("navigation-sidebar");
            for card in cards {
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&card.card.title))
                    .subtitle(glib::markup_escape_text(&self.where_is(card)))
                    .activatable(true)
                    .action_name("planner.open")
                    .action_target(&card.card.id.to_variant())
                    .build();
                list.append(&row);
            }
            let heading = gtk::Label::builder().label(day_title(date)).xalign(0.0).margin_start(6).build();
            heading.add_css_class("heading");
            let content =
                gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).width_request(260).build();
            content.append(&heading);
            content.append(&list);
            let more_text = fill(
                &ngettext("{n} more", "{n} more", u32::try_from(rest).unwrap_or(u32::MAX)),
                &[("n", &rest.to_string())],
            );
            let more = gtk::MenuButton::builder()
                .label(&more_text)
                .popover(&gtk::Popover::builder().child(&content).build())
                .halign(gtk::Align::Start)
                .css_classes(["flat", "planner-more"])
                .build();
            // Sin un nombre propio, el lector leería también todas las tarjetas del menú
            more.update_property(&[gtk::accessible::Property::Label(&more_text)]);
            cell.append(&more);
        }
        cell
    }

    fn chip(&self, card: &PlannerCard) -> gtk::Button {
        let content = gtk::Box::builder().spacing(6).build();
        let stripe = gtk::Box::builder().width_request(3).build();
        stripe.add_css_class("planner-stripe");
        match self.board_class(card) {
            Some(class) => stripe.add_css_class(&class),
            None => stripe.add_css_class("inbox"),
        }
        content.append(&stripe);
        content.append(
            &gtk::Label::builder()
                .label(&card.card.title)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .hexpand(true)
                .build(),
        );
        let button = gtk::Button::builder()
            .child(&content)
            .tooltip_text(&card.card.title)
            .action_name("planner.open")
            .action_target(&card.card.id.to_variant())
            .css_classes(["flat", "planner-chip"])
            .build();
        if card.card.is_completed() {
            button.add_css_class("completed");
        }
        button
    }
}
