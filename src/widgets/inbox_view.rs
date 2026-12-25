//! Bandeja de entrada: captura rápida de tareas propias, privadas, que luego se mueven a un tablero.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use aediles_core::replica::Place;
use gettextrs::gettext;
use gtk::gio;

use crate::session::{Event, Session};
use crate::widgets::board_view::{archive_with_undo, popup_menu};
use crate::widgets::card_tile::{TileContext, card_tile};
use crate::widgets::common::{offline_banner, outdated_banner};
use crate::widgets::{card_dialog, dialogs};

type InboxAction = (&'static str, Box<dyn Fn(&InboxView, &str)>);

pub struct InboxView {
    pub widget: adw::ToolbarView,
    session: Session,
    list: gtk::ListBox,
    stack: gtk::Stack,
    ids: RefCell<Vec<String>>,
    signature: RefCell<String>,
    listener: Cell<u64>,
}

impl Drop for InboxView {
    fn drop(&mut self) {
        self.session.disconnect(self.listener.get());
    }
}

impl InboxView {
    pub fn new(session: &Session) -> Rc<InboxView> {
        let header = adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new(&gettext("Inbox"), "")).build();
        let search = gtk::Button::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(gettext("Search"))
            .action_name("win.search")
            .build();
        header.pack_end(&search);

        let capture = adw::EntryRow::builder().title(gettext("Capture a task")).show_apply_button(true).build();
        let capture_group = adw::PreferencesGroup::builder()
            .description(gettext(
                "Your inbox is private. Write down whatever comes to mind and move it to a board later.",
            ))
            .build();
        capture_group.add(&capture);

        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list-separate");
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Inbox cards"))]);
        let empty = adw::StatusPage::builder()
            .icon_name("inbox-symbolic")
            .title(gettext("Inbox Zero"))
            .description(gettext("Nothing pending here"))
            .build();
        empty.add_css_class("compact");
        let stack = gtk::Stack::builder().vhomogeneous(false).build();
        stack.add_named(&list, Some("list"));
        stack.add_named(&empty, Some("empty"));

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(12)
            .margin_end(12)
            .build();
        content.append(&capture_group);
        content.append(&stack);
        let clamp = adw::Clamp::builder().maximum_size(640).child(&content).build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .vexpand(true)
            .build();
        let widget = adw::ToolbarView::new();
        widget.add_top_bar(&header);
        widget.add_top_bar(&offline_banner(session));
        widget.add_top_bar(&outdated_banner(session));
        widget.set_content(Some(&scroller));

        let view = Rc::new(InboxView {
            widget,
            session: session.clone(),
            list,
            stack,
            ids: RefCell::new(Vec::new()),
            signature: RefCell::new(String::new()),
            listener: Cell::new(0),
        });

        let weak = Rc::downgrade(&view);
        let submit = move |row: &adw::EntryRow| {
            let title = row.text().trim().to_owned();
            if title.is_empty() {
                return;
            }
            row.set_text("");
            if let Some(view) = weak.upgrade() {
                view.session.apply(|r| r.create_card(&Place::Inbox, &title, None));
            }
        };
        let submit = Rc::new(submit);
        let s = submit.clone();
        capture.connect_apply(move |row| s(row));
        capture.connect_entry_activated(move |row| submit(row));

        let weak = Rc::downgrade(&view);
        view.list.connect_row_activated(move |_, row| {
            let Some(view) = weak.upgrade() else { return };
            let id = view.ids.borrow().get(usize::try_from(row.index()).unwrap_or(usize::MAX)).cloned();
            if let Some(id) = id {
                card_dialog::present(&view.session, &id, &view.widget);
            }
        });

        let weak = Rc::downgrade(&view);
        let id = session.connect(move |_, event| {
            if let (Some(view), Event::Changed(changes)) = (weak.upgrade(), event)
                && (changes.inbox || !changes.cards.is_empty())
            {
                view.refresh();
            }
        });
        view.listener.set(id);
        view.refresh();
        view
    }

    pub fn focus_capture(&self) {
        if let Some(entry) = self.widget.content().and_then(|c| find_entry_row(&c)) {
            entry.grab_focus();
        }
    }

    fn refresh(self: &Rc<Self>) {
        let (cards, watches) = {
            let r = self.session.replica();
            (r.inbox_cards(), r.watches.clone())
        };
        let signature = serde_json::to_string(&cards).unwrap_or_default();
        if *self.signature.borrow() == signature {
            return;
        }
        *self.signature.borrow_mut() = signature;
        self.list.remove_all();
        self.stack.set_visible_child_name(if cards.is_empty() { "empty" } else { "list" });
        let (labels, members) = (HashMap::new(), HashMap::new());
        for card in &cards {
            let ctx = TileContext {
                session: &self.session,
                labels: &labels,
                members: &members,
                fields: &[],
                show_label_names: false,
                watching: watches.contains(&card.id),
                show_covers: true,
            };
            let (tile, summary) = card_tile(card, &ctx);
            let row = gtk::ListBoxRow::builder().child(&tile).activatable(true).build();
            row.update_property(&[gtk::accessible::Property::Label(&summary)]);
            self.add_menu(&row, &card.id, card.is_completed());
            self.list.append(&row);
        }
        *self.ids.borrow_mut() = cards.into_iter().map(|c| c.id).collect();
    }

    fn add_menu(self: &Rc<Self>, row: &gtk::ListBoxRow, card_id: &str, completed: bool) {
        let group = gio::SimpleActionGroup::new();
        let entries: [InboxAction; 3] = [
            ("move", Box::new(|v, id| dialogs::move_card(&v.session, id, &v.widget))),
            ("complete", Box::new(move |v, id| v.session.apply(|r| r.complete_card(id, !completed)))),
            ("archive", Box::new(|v, id| archive_with_undo(&v.session, id))),
        ];
        for (name, handler) in entries {
            let action = gio::SimpleAction::new(name, None);
            let (weak, id) = (Rc::downgrade(self), card_id.to_owned());
            action.connect_activate(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    handler(&view, &id);
                }
            });
            group.add_action(&action);
        }
        row.insert_action_group("card", Some(&group));
        let menu = gio::Menu::new();
        menu.append(Some(&gettext("_Move to a Board…")), Some("card.move"));
        menu.append(
            Some(&if completed { gettext("Mark as _Pending") } else { gettext("Mark as _Complete") }),
            Some("card.complete"),
        );
        menu.append(Some(&gettext("_Archive")), Some("card.archive"));
        let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
        let m = menu.clone();
        click.connect_pressed(move |gesture, _, x, y| {
            if let Some(widget) = gesture.widget() {
                popup_menu(&widget, &m, Some((x, y)));
            }
        });
        row.add_controller(click);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            let menu_key = key == gtk::gdk::Key::Menu
                || (key == gtk::gdk::Key::F10 && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK));
            if menu_key && let Some(widget) = controller.widget() {
                popup_menu(&widget, &menu, None);
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
        row.add_controller(keys);
    }
}

fn find_entry_row(widget: &gtk::Widget) -> Option<adw::EntryRow> {
    if let Some(row) = widget.downcast_ref::<adw::EntryRow>() {
        return Some(row.clone());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(found) = find_entry_row(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}
