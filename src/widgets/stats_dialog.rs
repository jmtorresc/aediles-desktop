//! Estadísticas de un tablero (docs/personalizacion.md#estadísticas): totales, y barras por lista
//! (con los días medios en ella), por etiqueta, por persona y por semana. Con conexión: las
//! calcula la API. Las barras son decorativas; cada fila dice sus números con palabras.

use adw::prelude::*;
use aediles_core::fields::format_number;
use aediles_core::model::{BoardStats, SumStats, WeekStats};
use gettextrs::{gettext, ngettext, npgettext};
use gtk::glib;

use crate::i18n::{color_name, fill, short_date};
use crate::session::{Connection, Session};
use crate::widgets::common::{label_class, status_page};

/// Ancho de una barra llena.
const BAR_WIDTH: i32 = 160;

pub fn present(session: &Session, board_id: &str, parent: &impl IsA<gtk::Widget>) {
    let board_name = session.replica().boards.get(board_id).map(|b| b.name.clone()).unwrap_or_default();
    let title = adw::WindowTitle::new(&gettext("Statistics"), &board_name);
    let header = adw::HeaderBar::builder().title_widget(&title).build();
    let stack = gtk::Stack::new();
    let loading = adw::StatusPage::builder().title(gettext("Loading Statistics…")).build();
    loading.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&loading))));
    stack.add_named(&loading, Some("loading"));
    stack.add_named(
        &status_page(
            "network-offline-symbolic",
            &gettext("Statistics Need a Connection"),
            Some(&gettext("They are calculated by the server. Try again when you are back online.")),
            None,
        ),
        Some("offline"),
    );
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    let dialog = adw::Dialog::builder()
        .title(gettext("Statistics"))
        .content_width(640)
        .content_height(760)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));

    if session.connection() != Connection::Online {
        stack.set_visible_child_name("offline");
        return;
    }
    let (api, board) = (session.api(), board_id.to_owned());
    let stack_weak = stack.downgrade();
    glib::spawn_future_local(async move {
        let result = crate::runtime::run(async move { api.board_stats(&board).await }).await;
        let Some(stack) = stack_weak.upgrade() else { return };
        match result {
            Ok(stats) => {
                stack.add_named(&content(&stats), Some("stats"));
                stack.set_visible_child_name("stats");
            }
            Err(e) => {
                tracing::info!("could not load the board statistics: {e}");
                stack.set_visible_child_name("offline");
            }
        }
    });
}

fn content(stats: &BoardStats) -> gtk::ScrolledWindow {
    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(24)
        .margin_top(18)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    page.append(&totals(stats));
    page.append(&lists(stats));
    if stats.labels.iter().any(|l| l.count > 0) {
        page.append(&labels(stats));
    }
    if stats.members.iter().any(|m| m.count > 0) {
        page.append(&members(stats));
    }
    for sum in &stats.sums {
        page.append(&sum_by_list(stats, sum));
        if !sum.members.is_empty() {
            page.append(&sum_by_person(stats, sum));
        }
    }
    page.append(&weeks(&stats.weekly));
    let clamp = adw::Clamp::builder().maximum_size(640).child(&page).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).vexpand(true).build()
}

/// Recuadros con los totales: el número grande y lo que cuenta.
fn totals(stats: &BoardStats) -> gtk::Widget {
    let t = &stats.totals;
    let wrap = adw::WrapBox::builder().child_spacing(12).line_spacing(12).justify(adw::JustifyMode::Fill).build();
    // Con contexto y plural: en inglés no cambian, pero en otros idiomas concuerdan con el número
    let items: [(i64, String); 7] = [
        (t.open, npgettext("stats total", "Open", "Open", plural(t.open))),
        (t.completed, npgettext("stats total", "Completed", "Completed", plural(t.completed))),
        (t.overdue, npgettext("stats total", "Overdue", "Overdue", plural(t.overdue))),
        (t.due_week, npgettext("stats total", "Due this week", "Due this week", plural(t.due_week))),
        (t.no_due, npgettext("stats total", "No due date", "No due date", plural(t.no_due))),
        (t.blocked, npgettext("stats total", "Blocked", "Blocked", plural(t.blocked))),
        (t.archived, npgettext("stats total", "Archived", "Archived", plural(t.archived))),
    ];
    for (value, label) in items {
        let tile = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .width_request(132)
            .css_classes(["card", "stats-total"])
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        let number = gtk::Label::builder().label(value.to_string()).xalign(0.0).margin_top(12).margin_start(12).build();
        number.add_css_class("numeric");
        let caption =
            gtk::Label::builder().label(&label).xalign(0.0).margin_bottom(12).margin_start(12).margin_end(12).build();
        caption.add_css_class("dimmed");
        tile.append(&number);
        tile.append(&caption);
        tile.update_property(&[gtk::accessible::Property::Label(&format!("{label}: {value}"))]);
        wrap.append(&tile);
    }
    wrap.upcast()
}

/// Barra proporcional a `value / max` (decorativa: el número está en el texto de la fila).
fn bar(value: i64, max: i64, secondary: bool) -> gtk::Box {
    let track = gtk::Box::builder()
        .width_request(BAR_WIDTH)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    track.add_css_class("stats-bar-track");
    if value > 0 && max > 0 {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let width = ((value as f64 / max as f64) * f64::from(BAR_WIDTH)).round().max(4.0) as i32;
        let fill = gtk::Box::builder().width_request(width).build();
        fill.add_css_class("stats-bar");
        if secondary {
            fill.add_css_class("secondary");
        }
        track.append(&fill);
    }
    track
}

/// Número para elegir el plural.
fn plural(n: i64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Texto con `{n}` (ya traducido con su plural).
fn counted(n: i64, pattern: &str) -> String {
    fill(pattern, &[("n", &n.to_string())])
}

fn lists(stats: &BoardStats) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(gettext("By List"))
        .description(gettext("Open cards, and how many days they have been in the list on average"))
        .build();
    let max = stats.lists.iter().map(|l| l.open).max().unwrap_or(0);
    for list in &stats.lists {
        let mut parts = vec![counted(list.open, &ngettext("{n} open", "{n} open", plural(list.open)))];
        if list.overdue > 0 {
            parts.push(counted(list.overdue, &ngettext("{n} overdue", "{n} overdue", plural(list.overdue))));
        }
        if list.completed > 0 {
            parts.push(counted(list.completed, &ngettext("{n} completed", "{n} completed", plural(list.completed))));
        }
        if let Some(days) = list.avg_days_in_list {
            parts.push(fill(&gettext("{days} days in the list on average"), &[("days", &format_days(days))]));
        }
        let row =
            adw::ActionRow::builder().title(glib::markup_escape_text(&list.name)).subtitle(parts.join(" · ")).build();
        row.add_suffix(&bar(list.open, max, false));
        described(&row);
        group.add(&row);
    }
    if stats.lists.is_empty() {
        group.add(&adw::ActionRow::builder().title(gettext("This board has no lists")).build());
    }
    group
}

fn format_days(days: f64) -> String {
    if (days - days.round()).abs() < 0.05 { format!("{days:.0}") } else { format!("{days:.1}") }
}

fn labels(stats: &BoardStats) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(gettext("By Label")).build();
    let max = stats.labels.iter().map(|l| l.count).max().unwrap_or(0);
    for label in &stats.labels {
        let name = label.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| color_name(&label.color));
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&name))
            .subtitle(counted(label.count, &ngettext("{n} open card", "{n} open cards", plural(label.count))))
            .build();
        let dot = gtk::Box::builder()
            .width_request(16)
            .height_request(16)
            .valign(gtk::Align::Center)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        dot.add_css_class(&label_class(&label.color));
        dot.add_css_class("label-dot");
        row.add_prefix(&dot);
        row.add_suffix(&bar(label.count, max, false));
        described(&row);
        group.add(&row);
    }
    group
}

fn members(stats: &BoardStats) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(gettext("By Person")).build();
    let max = stats.members.iter().map(|m| m.count).max().unwrap_or(0);
    for member in &stats.members {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&member.name))
            .subtitle(counted(
                member.count,
                &ngettext("{n} open card assigned", "{n} open cards assigned", plural(member.count)),
            ))
            .build();
        row.add_prefix(&adw::Avatar::new(24, Some(&member.name), true));
        row.add_suffix(&bar(member.count, max, false));
        described(&row);
        group.add(&row);
    }
    group
}

/// Un total con su unidad, con el separador decimal del idioma.
fn amount(value: f64, unit: Option<&str>) -> String {
    let number =
        format_number(aediles_core::lists::round_total(value), crate::widgets::custom_fields::decimal_separator());
    match unit.map(str::trim).filter(|u| !u.is_empty()) {
        Some(unit) => fill(&gettext("{total} {unit}"), &[("total", &number), ("unit", unit)]),
        None => number,
    }
}

/// Para las barras: el total en centésimas (las negativas no tienen barra).
#[allow(clippy::cast_possible_truncation)]
fn bar_units(value: f64) -> i64 {
    (value * 100.0).round().clamp(0.0, 1e15) as i64
}

/// Total de un campo de número, por lista (docs/personalizacion.md#suma-de-campos).
fn sum_by_list(stats: &BoardStats, sum: &SumStats) -> adw::PreferencesGroup {
    let unit = sum.unit.as_deref();
    let group = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(&fill(&gettext("{field} by List"), &[("field", &sum.name)])))
        .description(glib::markup_escape_text(&fill(
            &gettext("Total of the cards that are not archived: {total}"),
            &[("total", &amount(sum.total, unit))],
        )))
        .build();
    let max = sum.lists.iter().map(|l| bar_units(l.total)).max().unwrap_or(0);
    // En el orden de las listas del tablero
    for list in &stats.lists {
        let total = sum.lists.iter().find(|l| l.id == list.id).map_or(0.0, |l| l.total);
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&list.name))
            .subtitle(glib::markup_escape_text(&amount(total, unit)))
            .build();
        row.add_suffix(&bar(bar_units(total), max, false));
        described(&row);
        group.add(&row);
    }
    group
}

/// Total de un campo de número por persona (las tarjetas de varias cuentan para cada una).
fn sum_by_person(stats: &BoardStats, sum: &SumStats) -> adw::PreferencesGroup {
    let unit = sum.unit.as_deref();
    let group = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(&fill(&gettext("{field} by Person"), &[("field", &sum.name)])))
        .build();
    let max = sum.members.iter().map(|m| bar_units(m.total)).max().unwrap_or(0);
    for part in &sum.members {
        let name = stats.members.iter().find(|m| m.id == part.id).map_or_else(String::new, |m| m.name.clone());
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&name))
            .subtitle(glib::markup_escape_text(&amount(part.total, unit)))
            .build();
        row.add_prefix(&adw::Avatar::new(24, Some(&name), true));
        row.add_suffix(&bar(bar_units(part.total), max, false));
        described(&row);
        group.add(&row);
    }
    group
}

/// Semanas, de la más reciente a la más antigua: dos barras (creadas y completadas).
fn weeks(weekly: &[WeekStats]) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Last 12 Weeks"))
        .description(gettext("Cards created and completed each week"))
        .build();
    let max = weekly.iter().map(|w| w.created.max(w.completed)).max().unwrap_or(0);
    for week in weekly.iter().rev() {
        let start = glib::DateTime::from_iso8601(&format!("{}T00:00:00", week.week), Some(&glib::TimeZone::local()))
            .map_or_else(|_| week.week.clone(), |d| short_date(&d));
        let row = adw::ActionRow::builder()
            .title(fill(&gettext("Week of {date}"), &[("date", &start)]))
            .subtitle(format!(
                "{} · {}",
                counted(week.created, &ngettext("{n} created", "{n} created", plural(week.created))),
                counted(week.completed, &ngettext("{n} completed", "{n} completed", plural(week.completed))),
            ))
            .build();
        let bars =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).valign(gtk::Align::Center).build();
        bars.append(&bar(week.created, max, true));
        bars.append(&bar(week.completed, max, false));
        row.add_suffix(&bars);
        described(&row);
        group.add(&row);
    }
    group
}

/// El subtítulo de la fila (los números) como descripción accesible: el lector lo lee junto al
/// título al recorrer las filas, y no solo el nombre de la lista, etiqueta o persona.
fn described(row: &adw::ActionRow) {
    let subtitle = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
    let plain = gtk::pango::parse_markup(&subtitle, '\0').map(|(_, text, _)| text.to_string()).unwrap_or(subtitle);
    if !plain.is_empty() {
        row.upcast_ref::<gtk::Widget>().update_property(&[gtk::accessible::Property::Description(&plain)]);
    }
}
