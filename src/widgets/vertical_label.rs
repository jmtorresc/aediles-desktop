//! Texto en vertical (de arriba abajo), para el nombre de una lista plegada: GTK 4 ya no gira
//! etiquetas, así que se mide con el ancho y el alto cambiados y se dibuja girado 90°. Si no
//! cabe, se recorta con puntos suspensivos.

use gtk::glib;
use gtk::glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{graphene, pango};

/// Alto natural como mucho: un nombre muy largo no estira la columna plegada.
const MAX_NATURAL: i32 = 320;

mod imp {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    pub struct VerticalLabel {
        pub text: RefCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for VerticalLabel {
        const NAME: &'static str = "AedilesVerticalLabel";
        type Type = super::VerticalLabel;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("verticallabel");
            klass.set_accessible_role(gtk::AccessibleRole::Label);
        }
    }

    impl ObjectImpl for VerticalLabel {}

    impl WidgetImpl for VerticalLabel {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let layout = self.obj().create_pango_layout(Some(&self.text.borrow()));
            let (width, height) = layout.pixel_size();
            match orientation {
                // Girado: lo ancho del texto es su alto
                gtk::Orientation::Horizontal => (height, height, -1, -1),
                _ => (height.min(width), width.min(MAX_NATURAL), -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let layout = widget.create_pango_layout(Some(&self.text.borrow()));
            layout.set_width(widget.height() * pango::SCALE);
            layout.set_ellipsize(pango::EllipsizeMode::End);
            let (_, height) = layout.pixel_size();
            snapshot.save();
            // Tras girar 90° (sentido horario), el texto va de arriba abajo, centrado
            #[allow(clippy::cast_precision_loss)]
            let x = (widget.width() + height) as f32 / 2.0;
            snapshot.translate(&graphene::Point::new(x, 0.0));
            snapshot.rotate(90.0);
            snapshot.append_layout(&layout, &widget.color());
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct VerticalLabel(ObjectSubclass<imp::VerticalLabel>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl VerticalLabel {
    pub fn new(text: &str) -> VerticalLabel {
        let label: VerticalLabel = glib::Object::new();
        label.set_text(text);
        label
    }

    pub fn set_text(&self, text: &str) {
        if *self.imp().text.borrow() == text {
            return;
        }
        self.imp().text.replace(text.to_owned());
        self.update_property(&[gtk::accessible::Property::Label(text)]);
        self.queue_resize();
    }
}
