//! Caja de texto con Markdown para descripciones y comentarios
//! (docs/personalizacion.md#editor-de-texto): una barra de botones para quien no lo conoce y el
//! formato a la vista mientras se escribe. El texto sigue siendo Markdown, así que también se
//! puede escribir a mano. GTK y libadwaita no tienen un componente así.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::format::{self, Edit, Format};
use aediles_core::highlight::{self, Style};
use gettextrs::gettext;
use gtk::{gdk, gio, glib};

/// Cuándo se ve la barra de botones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toolbar {
    Always,
    /// Al escribir: con el foco dentro o con texto (la caja de comentario, para no ocupar sitio).
    WhileWriting,
}

#[derive(Clone)]
pub struct MarkdownEditor {
    pub widget: gtk::Box,
    pub view: gtk::TextView,
}

/// Botones de la barra, por grupos: acción, icono, nombre y tecla (con Ctrl).
fn buttons() -> [Vec<(&'static str, &'static str, String, &'static str)>; 3] {
    [
        vec![
            ("bold", "format-text-bold-symbolic", gettext("Bold"), "B"),
            ("italic", "format-text-italic-symbolic", gettext("Italic"), "I"),
            ("underline", "format-text-underline-symbolic", gettext("Underline"), "U"),
            ("strikethrough", "format-text-strikethrough-symbolic", gettext("Strikethrough"), ""),
        ],
        vec![
            ("bullets", "view-list-bullet-symbolic", gettext("Bulleted List"), ""),
            ("numbers", "view-list-ordered-symbolic", gettext("Numbered List"), ""),
            ("tasks", "checkbox-checked-symbolic", gettext("Task List"), ""),
            ("quote", "quote-symbolic", gettext("Quote"), ""),
        ],
        vec![("link", "link-symbolic", gettext("Link"), "K"), ("code", "code-symbolic", gettext("Code"), "")],
    ]
}

const FORMATS: [(&str, Format); 14] = [
    ("heading-0", Format::Heading(0)),
    ("heading-1", Format::Heading(1)),
    ("heading-2", Format::Heading(2)),
    ("heading-3", Format::Heading(3)),
    ("bold", Format::Bold),
    ("italic", Format::Italic),
    ("underline", Format::Underline),
    ("strikethrough", Format::Strikethrough),
    ("bullets", Format::Bullets),
    ("numbers", Format::Numbers),
    ("tasks", Format::Tasks),
    ("quote", Format::Quote),
    ("link", Format::Link),
    ("code", Format::Code),
];

impl MarkdownEditor {
    /// `name` la describe a los lectores de pantalla; `placeholder` se ve con la caja vacía.
    pub fn new(name: &str, placeholder: Option<&str>, heights: (i32, i32), toolbar: Toolbar) -> MarkdownEditor {
        let view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(9)
            .bottom_margin(9)
            .left_margin(12)
            .right_margin(12)
            .build();
        view.update_property(&[gtk::accessible::Property::Label(name)]);
        let scroller = gtk::ScrolledWindow::builder()
            .child(&view)
            .min_content_height(heights.0)
            .max_content_height(heights.1)
            .propagate_natural_height(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let overlay = gtk::Overlay::builder().child(&scroller).build();
        if let Some(text) = placeholder {
            overlay.add_overlay(&placeholder_label(&view, text));
        }
        let bar = toolbar_box();
        let revealer = gtk::Revealer::builder()
            .child(&bar)
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .reveal_child(toolbar == Toolbar::Always)
            .build();
        // `overflow` recorta el contenido a las esquinas redondeadas: el fondo de la caja de texto
        // es cuadrado y tapaba el borde de la tarjeta
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card", "markdown-editor"])
            .build();
        widget.append(&revealer);
        widget.append(&overlay);

        let editor = MarkdownEditor { widget, view };
        editor.setup_actions();
        editor.setup_keys();
        editor.setup_styles();
        if toolbar == Toolbar::WhileWriting {
            editor.reveal_while_writing(&revealer);
        }
        editor
    }

    pub fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).trim().to_owned()
    }

    /// Cambia todo el texto; deshacer no vuelve al anterior.
    pub fn set_text(&self, text: &str) {
        let buffer = self.view.buffer();
        buffer.begin_irreversible_action();
        buffer.set_text(text);
        buffer.end_irreversible_action();
    }

    /// Acciones `markdown.*` de la caja: las usan los botones y los atajos. `Ctrl+I` y `Ctrl+K`
    /// son también de la ventana, que las busca aquí antes (`format_focused`).
    fn setup_actions(&self) {
        let group = gio::SimpleActionGroup::new();
        for (name, format) in FORMATS {
            let action = gio::SimpleAction::new(name, None);
            let view = self.view.downgrade();
            action.connect_activate(move |_, _| {
                if let Some(view) = view.upgrade() {
                    apply_format(&view, format);
                }
            });
            group.add_action(&action);
        }
        self.widget.insert_action_group("markdown", Some(&group));
    }

    fn setup_keys(&self) {
        // Con un método de entrada a medias (chino, japonés, acentos muertos), Intro es suyo
        let composing = Rc::new(Cell::new(false));
        let state = composing.clone();
        self.view.connect_preedit_changed(move |_, text| state.set(!text.is_empty()));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let view = self.view.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(view) = view.upgrade() else { return glib::Propagation::Proceed };
            let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
            if modifiers.is_empty() && matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) && !composing.get() {
                return continue_list(&view);
            }
            if modifiers != gdk::ModifierType::CONTROL_MASK {
                return glib::Propagation::Proceed;
            }
            let format = match key.to_lower() {
                gdk::Key::b => Format::Bold,
                gdk::Key::i => Format::Italic,
                gdk::Key::u => Format::Underline,
                gdk::Key::k => Format::Link,
                _ => return glib::Propagation::Proceed,
            };
            apply_format(&view, format);
            glib::Propagation::Stop
        });
        self.view.add_controller(keys);
    }

    /// El formato, a la vista mientras se escribe.
    fn setup_styles(&self) {
        let buffer = self.view.buffer();
        let heading = |scale: f64| gtk::TextTag::builder().weight(700).scale(scale);
        let tags = [
            (Style::Heading(1), heading(1.4).build()),
            (Style::Heading(2), heading(1.2).build()),
            (Style::Heading(3), heading(1.05).build()),
            (Style::Quote, gtk::TextTag::builder().style(gtk::pango::Style::Italic).left_margin(24).build()),
            (Style::Bold, gtk::TextTag::builder().weight(700).build()),
            (Style::Italic, gtk::TextTag::builder().style(gtk::pango::Style::Italic).build()),
            (Style::Underline, gtk::TextTag::builder().underline(gtk::pango::Underline::Single).build()),
            (Style::Strikethrough, gtk::TextTag::builder().strikethrough(true).build()),
            (Style::Code, gtk::TextTag::builder().family(crate::config::MONOSPACE).build()),
            (Style::Link, gtk::TextTag::new(None)),
            // La última manda sobre las demás: las marcas, siempre atenuadas
            (Style::Mark, gtk::TextTag::new(None)),
        ];
        for (_, tag) in &tags {
            buffer.tag_table().add(tag);
        }
        // Los colores dependen del tema (claro, oscuro, alto contraste) y del acento del sistema
        let (link, mark) = (tags[9].1.clone(), tags[10].1.clone());
        let view = self.view.downgrade();
        let recolor = Rc::new(move || {
            let Some(view) = view.upgrade() else { return };
            let style = adw::StyleManager::default();
            link.set_foreground_rgba(Some(&style.accent_color_rgba()));
            let alpha = if style.is_high_contrast() { 0.8 } else { 0.5 };
            mark.set_foreground_rgba(Some(&view.color().with_alpha(alpha)));
        });
        let r = recolor.clone();
        self.view.connect_map(move |_| r());
        let manager = adw::StyleManager::default();
        let handlers: Vec<glib::SignalHandlerId> = {
            let (a, b, c) = (recolor.clone(), recolor.clone(), recolor);
            vec![
                manager.connect_dark_notify(move |_| on_idle(&a)),
                manager.connect_high_contrast_notify(move |_| on_idle(&b)),
                manager.connect_accent_color_rgba_notify(move |_| on_idle(&c)),
            ]
        };
        let handlers = Cell::new(handlers);
        self.view.connect_destroy(move |_| {
            for id in handlers.take() {
                adw::StyleManager::default().disconnect(id);
            }
        });
        buffer.connect_changed(move |buffer| {
            let (start, end) = buffer.bounds();
            for (_, tag) in &tags {
                buffer.remove_tag(tag, &start, &end);
            }
            for span in highlight::spans(&buffer.text(&start, &end, true)) {
                if let Some((_, tag)) = tags.iter().find(|(style, _)| *style == span.style) {
                    buffer.apply_tag(tag, &iter_at(buffer, span.range.start), &iter_at(buffer, span.range.end));
                }
            }
        });
    }

    fn reveal_while_writing(&self, revealer: &gtk::Revealer) {
        let focus = gtk::EventControllerFocus::new();
        let update = {
            let (focus, view, revealer) = (focus.downgrade(), self.view.downgrade(), revealer.downgrade());
            move || {
                if let (Some(focus), Some(view), Some(revealer)) = (focus.upgrade(), view.upgrade(), revealer.upgrade())
                {
                    revealer.set_reveal_child(focus.contains_focus() || view.buffer().char_count() > 0);
                }
            }
        };
        let update = Rc::new(update);
        let u = update.clone();
        focus.connect_contains_focus_notify(move |_| u());
        self.view.buffer().connect_changed(move |_| update());
        self.widget.add_controller(focus);
    }
}

/// Espera a que el tema nuevo llegue a los widgets antes de leer sus colores.
fn on_idle(recolor: &Rc<impl Fn() + 'static>) {
    let recolor = recolor.clone();
    glib::idle_add_local_once(move || recolor());
}

fn placeholder_label(view: &gtk::TextView, text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .halign(gtk::Align::Start)
        .valign(gtk::Align::Start)
        .margin_top(9)
        .margin_start(12)
        .can_target(false)
        .css_classes(["dimmed"])
        .build();
    let weak = label.downgrade();
    view.buffer().connect_changed(move |buffer| {
        if let Some(label) = weak.upgrade() {
            label.set_visible(buffer.char_count() == 0);
        }
    });
    label
}

fn toolbar_box() -> adw::WrapBox {
    let bar = adw::WrapBox::builder().child_spacing(6).line_spacing(0).css_classes(["markdown-toolbar"]).build();
    let accessible = bar.upcast_ref::<gtk::Widget>();
    accessible.set_accessible_role(gtk::AccessibleRole::Toolbar);
    accessible.update_property(&[gtk::accessible::Property::Label(&gettext("Text Formatting"))]);
    let headings = gio::Menu::new();
    for (name, label) in [
        ("heading-1", gettext("Heading _1")),
        ("heading-2", gettext("Heading _2")),
        ("heading-3", gettext("Heading _3")),
        ("heading-0", gettext("_Normal Text")),
    ] {
        headings.append(Some(&label), Some(&format!("markdown.{name}")));
    }
    let heading = gtk::MenuButton::builder()
        .icon_name("heading-symbolic")
        .tooltip_text(gettext("Heading"))
        .menu_model(&headings)
        .css_classes(["flat"])
        .build();
    let first = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    first.append(&heading);
    for (index, buttons) in buttons().into_iter().enumerate() {
        // Los títulos van con el primer grupo
        let group = if index == 0 { first.clone() } else { gtk::Box::new(gtk::Orientation::Horizontal, 0) };
        for (action, icon, name, key) in buttons {
            let tooltip = if key.is_empty() { name.clone() } else { format!("{name} (Ctrl+{key})") };
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .action_name(format!("markdown.{action}"))
                // El foco se queda en el texto, con su selección
                .focus_on_click(false)
                .css_classes(["flat"])
                .build();
            button.update_property(&[gtk::accessible::Property::Label(&name)]);
            group.append(&button);
        }
        bar.append(&group);
    }
    bar
}

/// Aplica un atajo a la caja de Markdown que tiene el foco, si es que lo tiene alguna. La ventana
/// lo prueba antes que sus propias acciones con la misma tecla.
pub fn format_focused(window: &impl IsA<gtk::Root>, action: &str) -> bool {
    window
        .focus()
        .filter(|focus| focus.is::<gtk::TextView>())
        .is_some_and(|focus| focus.activate_action(&format!("markdown.{action}"), None).is_ok())
}

fn iter_at(buffer: &gtk::TextBuffer, at: usize) -> gtk::TextIter {
    buffer.iter_at_offset(i32::try_from(at).unwrap_or(i32::MAX))
}

fn offset(iter: &gtk::TextIter) -> usize {
    usize::try_from(iter.offset()).unwrap_or(0)
}

fn apply_format(view: &gtk::TextView, format: Format) {
    let buffer = view.buffer();
    let (start, end) = buffer.selection_bounds().unwrap_or_else(|| {
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        (cursor, cursor)
    });
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    apply_edit(view, &format::apply(&text, (offset(&start), offset(&end)), format));
    view.grab_focus();
}

fn continue_list(view: &gtk::TextView) -> glib::Propagation {
    let buffer = view.buffer();
    if buffer.has_selection() {
        return glib::Propagation::Proceed;
    }
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    match format::continue_list(&text, offset(&buffer.iter_at_mark(&buffer.get_insert()))) {
        Some(edit) => {
            apply_edit(view, &edit);
            glib::Propagation::Stop
        }
        None => glib::Propagation::Proceed,
    }
}

/// Un solo paso de deshacer por cambio.
fn apply_edit(view: &gtk::TextView, edit: &Edit) {
    let buffer = view.buffer();
    buffer.begin_user_action();
    let mut start = iter_at(&buffer, edit.start);
    buffer.delete(&mut start, &mut iter_at(&buffer, edit.end));
    buffer.insert(&mut start, &edit.text);
    buffer.end_user_action();
    buffer.select_range(&iter_at(&buffer, edit.selection.1), &iter_at(&buffer, edit.selection.0));
    view.scroll_mark_onscreen(&buffer.get_insert());
}
