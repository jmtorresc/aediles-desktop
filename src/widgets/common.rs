//! Piezas pequeñas compartidas por las vistas.

use adw::prelude::*;
use aediles_core::Error;
use aediles_core::model::{Label, UserSummary};
use gettextrs::{gettext, ngettext};

use crate::i18n::{color_name, fill};
use crate::session::{Connection, Event, Session};

pub const LABEL_COLORS: [&str; 10] =
    ["green", "yellow", "orange", "red", "purple", "blue", "sky", "lime", "pink", "gray"];

/// El Markdown de una descripción o un comentario, para una etiqueta. `<tt>` es la letra de ancho
/// fijo del sistema: en Windows se pide por su nombre la que lleva el paquete (`fonts.rs`).
pub fn markdown_markup(markdown: &str) -> String {
    let markup = aediles_core::markdown::to_pango(markdown);
    if cfg!(windows) {
        let open = format!("<span font_family=\"{}\">", crate::config::MONOSPACE);
        return markup.replace("<tt>", &open).replace("</tt>", "</span>");
    }
    markup
}

/// Nombre accesible de un campo editable y de su texto interno: los lectores de pantalla llegan
/// al `gtk::Text` de un `EditableLabel` o de un `SearchEntry`, que si no se queda sin nombre.
pub fn label_editable(widget: &(impl IsA<gtk::Editable> + IsA<gtk::Widget>), label: &str) {
    widget.upcast_ref::<gtk::Widget>().update_property(&[gtk::accessible::Property::Label(label)]);
    if let Some(inner) = widget.delegate() {
        // Un `AdwEntryRow` sin título enlaza su texto con ese título vacío, que manda sobre el rótulo
        inner.reset_relation(gtk::AccessibleRelation::LabelledBy);
        inner.update_property(&[gtk::accessible::Property::Label(label)]);
    }
}

/// Un `GtkEditableLabel` no parte líneas: con un texto largo su anchura mínima es la del texto
/// entero y ensancha lo que lo contiene (el detalle de una tarjeta con un título largo se hacía
/// tan ancho como el título). Se deja partir su etiqueta interna, por palabras y, si hace falta,
/// dentro de ellas; al editar, el campo sigue siendo de una línea y se desplaza.
pub fn wrap_editable_label(editable: &gtk::EditableLabel) {
    fn labels(widget: &gtk::Widget, found: &mut Vec<gtk::Label>) {
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(label) = current.downcast_ref::<gtk::Label>() {
                found.push(label.clone());
            }
            labels(&current, found);
            child = current.next_sibling();
        }
    }
    let mut found = Vec::new();
    labels(editable.upcast_ref(), &mut found);
    for label in found {
        label.set_single_line_mode(false);
        label.set_ellipsize(gtk::pango::EllipsizeMode::None);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_xalign(0.0);
    }
}

/// Pone la etiqueta en edición al soltar el clic y no al pulsar, como hace GTK: así se puede
/// arrastrar lo que la contiene cogiéndolo por ella. Con el teclado no cambia.
pub fn edit_on_release(editable: &gtk::EditableLabel) {
    // Fuera el clic de GTK y su arrastre (se lleva el nombre como texto), que pueden estar en el
    // componente o en su etiqueta interna. Los del campo de texto no se tocan: son los de editar
    fn disable_gestures(widget: &gtk::Widget) {
        if widget.is::<gtk::Text>() {
            return;
        }
        let controllers = widget.observe_controllers();
        for controller in (0..controllers.n_items()).filter_map(|i| controllers.item(i)) {
            if let Ok(controller) = controller.downcast::<gtk::EventController>()
                && (controller.is::<gtk::GestureClick>() || controller.is::<gtk::DragSource>())
            {
                controller.set_propagation_phase(gtk::PropagationPhase::None);
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            disable_gestures(&current);
            child = current.next_sibling();
        }
    }
    disable_gestures(editable.upcast_ref());
    let click = gtk::GestureClick::new();
    click.connect_released(|gesture, _, _, _| {
        if let Some(label) = gesture.widget().and_downcast::<gtk::EditableLabel>()
            && label.is_editable()
            && !label.is_editing()
        {
            label.start_editing();
        }
    });
    editable.add_controller(click);
}

pub fn label_class(color: &str) -> String {
    let key = if LABEL_COLORS.contains(&color) { color } else { "gray" };
    format!("label-{key}")
}

/// Nombre visible de una etiqueta: el suyo o el de su color.
pub fn label_name(label: &Label) -> String {
    label.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| color_name(&label.color))
}

/// Píldora de color de una etiqueta. Sin nombre y sin modo daltónicos, una barra compacta.
pub fn label_pill(label: &Label, show_names: bool) -> gtk::Label {
    let named = label.name.as_deref().is_some_and(|n| !n.trim().is_empty());
    let text = if named || show_names { label_name(label) } else { String::new() };
    let pill = gtk::Label::builder().label(&text).ellipsize(gtk::pango::EllipsizeMode::End).max_width_chars(20).build();
    pill.add_css_class("label-pill");
    pill.add_css_class(&label_class(&label.color));
    if text.is_empty() {
        pill.add_css_class("compact");
    }
    pill.set_tooltip_text(Some(&label_name(label)));
    pill
}

/// Avatar de una persona, con su foto si la tiene (se descarga una sola vez).
pub fn avatar(session: &Session, user: &UserSummary, size: i32) -> adw::Avatar {
    let avatar = adw::Avatar::new(size, Some(&user.name), true);
    avatar.set_tooltip_text(Some(&user.name));
    if let Some(url) = &user.avatar_url {
        let weak = avatar.downgrade();
        session.texture(url, move |texture| {
            if let Some(avatar) = weak.upgrade() {
                avatar.set_custom_image(Some(&texture));
            }
        });
    }
    avatar
}

/// Indicador pequeño con icono y texto opcional (insignias de las tarjetas).
pub fn badge(icon: &str, text: Option<&str>, tooltip: &str) -> gtk::Box {
    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    badge.add_css_class("badge");
    badge.add_css_class("dimmed");
    // Decorativo: la tarjeta lleva un resumen accesible con todo lo que dicen sus insignias
    badge.append(&gtk::Image::builder().icon_name(icon).accessible_role(gtk::AccessibleRole::Presentation).build());
    if let Some(text) = text {
        let label = gtk::Label::new(Some(text));
        label.add_css_class("numeric");
        badge.append(&label);
    }
    badge.set_tooltip_text(Some(tooltip));
    badge
}

/// Aviso «Sin conexión · N cambios pendientes» bajo la barra de cabecera; se actualiza solo.
pub fn offline_banner(session: &Session) -> adw::Banner {
    let banner = adw::Banner::new("");
    banner.set_button_label(Some(&gettext("Retry")));
    let weak = session.downgrade();
    banner.connect_button_clicked(move |_| {
        if let Some(session) = weak.upgrade() {
            session.retry_now();
        }
    });
    update_banner(&banner, session);
    let banner_weak = banner.downgrade();
    let id = session.connect(move |session, event| {
        if matches!(event, Event::Status)
            && let Some(banner) = banner_weak.upgrade()
        {
            update_banner(&banner, session);
        }
    });
    let weak = session.downgrade();
    banner.connect_destroy(move |_| {
        if let Some(session) = weak.upgrade() {
            session.disconnect(id);
        }
    });
    banner
}

/// Aviso permanente cuando el servidor ya no admite esta versión de la aplicación.
pub fn outdated_banner(session: &Session) -> adw::Banner {
    let banner = adw::Banner::new(&gettext("This version of Aediles is too old for the server. Update it."));
    banner.set_revealed(session.requires_update());
    let banner_weak = banner.downgrade();
    let id = session.connect(move |session, event| {
        if matches!(event, Event::Status)
            && let Some(banner) = banner_weak.upgrade()
        {
            banner.set_revealed(session.requires_update());
        }
    });
    let weak = session.downgrade();
    banner.connect_destroy(move |_| {
        if let Some(session) = weak.upgrade() {
            session.disconnect(id);
        }
    });
    banner
}

fn update_banner(banner: &adw::Banner, session: &Session) {
    let offline = session.connection() == Connection::Offline;
    let pending = session.pending();
    let n = u32::try_from(pending).unwrap_or(u32::MAX);
    let pending_text = pending.to_string();
    let count = [("n", pending_text.as_str())];
    let title = match (session.untrusted(), pending) {
        (false, 0) => gettext("Offline"),
        (false, _) => fill(&ngettext("Offline · {n} change pending", "Offline · {n} changes pending", n), &count),
        (true, 0) => gettext("Cannot verify the server"),
        (true, _) => fill(
            &ngettext(
                "Cannot verify the server · {n} change pending",
                "Cannot verify the server · {n} changes pending",
                n,
            ),
            &count,
        ),
    };
    banner.set_title(&title);
    banner.set_revealed(offline);
}

/// Por qué falló una subida (adjunto, imagen de fondo, importación): el tamaño, la conexión
/// (`offline`) u otro motivo. Un 413 sin explicación de la API suele venir de un proxy por
/// delante (nginx corta en 1 MB si no se configura): el «Payload Too Large» del protocolo no
/// le dice nada a nadie.
pub fn upload_error(error: &Error, offline: &str) -> String {
    if error.is_too_large() {
        gettext("The server does not accept files this big. Whoever runs it can raise its upload limit.")
    } else if error.is_transient() {
        offline.to_owned()
    } else {
        error.to_string()
    }
}

/// Por qué no se conecta cuando el certificado del servidor no se puede verificar: la conexión
/// no sería segura y es cosa de quien administra el servidor (el motivo técnico va al registro).
pub fn untrusted_server_message() -> String {
    gettext(
        "The security certificate of the server could not be verified, so the connection would not be safe. If the server belongs to your organization, let whoever runs it know.",
    )
}

/// Página de estado vacía con icono, título, descripción y una acción opcional.
pub fn status_page(
    icon: &str,
    title: &str,
    description: Option<&str>,
    action: Option<(&str, &str)>,
) -> adw::StatusPage {
    let page = adw::StatusPage::builder().icon_name(icon).title(title).build();
    if let Some(description) = description {
        page.set_description(Some(description));
    }
    if let Some((label, action_name)) = action {
        let button = gtk::Button::builder()
            .label(label)
            .action_name(action_name)
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        page.set_child(Some(&button));
    }
    page
}

/// Botón con icono y texto, plano (barras de acciones de la tarjeta).
pub fn icon_label_button(icon: &str, label: &str) -> adw::ButtonContent {
    adw::ButtonContent::builder().icon_name(icon).label(label).use_underline(true).build()
}

#[cfg(test)]
mod tests {
    use aediles_core::error::ApiError;

    use super::*;

    fn api(status: u16, message: &str) -> Error {
        Error::Api(ApiError { status, message: message.to_owned(), errors: vec![], code: None, retry_after: None })
    }

    #[test]
    fn explains_uploads_cut_by_size_instead_of_the_protocol_text() {
        // El 413 de un proxy llega sin mensaje de la API: el cliente veía «Payload Too Large»
        let message = upload_error(&api(413, "Payload Too Large"), "offline");
        assert!(message.starts_with("The server does not accept files this big"), "{message}");
        assert_eq!(upload_error(&Error::Network("down".into()), "offline"), "offline");
        assert_eq!(upload_error(&api(503, "Service Unavailable"), "offline"), "offline");
        // Los demás errores dicen lo que explica la API (validación, permisos…)
        assert_eq!(upload_error(&api(422, "La imagen no es válida."), "offline"), "La imagen no es válida.");
    }
}
