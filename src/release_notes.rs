//! Historial de versiones de la sección «Novedades» del diálogo «Acerca de» (mismo patrón que Veredarii).
//!
//! Las notas salen de `<releases>` del metainfo de AppStream, incluido en el GResource. Ese
//! fichero es también el que muestran GNOME Software y Flathub, así que es el único sitio
//! donde se escriben los cambios de cada versión.

use gettextrs::gettext;
use gtk::{gio, glib};

const METAINFO_RESOURCE: &str = "/com/jamonete/Aediles/metainfo.xml";

/// A release and its notes as Pango-like markup understood by `AdwAboutDialog`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub date: Option<String>,
    pub notes: String,
}

/// Every release, newest first.
pub fn releases() -> Vec<Release> {
    match gio::resources_lookup_data(METAINFO_RESOURCE, gio::ResourceLookupFlags::NONE) {
        Ok(bytes) => std::str::from_utf8(&bytes).map(parse_releases).unwrap_or_default(),
        Err(e) => {
            tracing::warn!("could not read the release notes: {e}");
            Vec::new()
        }
    }
}

/// Release notes of every version, newest first. `AdwAboutDialog` already titles the
/// page with the current version, so that release only shows its date; older ones get
/// a “Version X · date” heading.
pub fn history_markup(current_version: &str) -> String {
    releases()
        .iter()
        .map(|release| {
            let date = release.date.as_deref().and_then(format_date);
            let heading = if release.version == current_version {
                date.unwrap_or_default()
            } else {
                let mut heading = gettext("Version {}").replace("{}", &release.version);
                if let Some(date) = date {
                    heading.push_str(" · ");
                    heading.push_str(&date);
                }
                heading
            };
            if heading.is_empty() {
                release.notes.clone()
            } else {
                format!("<p><em>{}</em></p>{}", glib::markup_escape_text(&heading), release.notes)
            }
        })
        .collect()
}

/// Formats an ISO date (`2026-11-23`) with the user's locale.
fn format_date(date: &str) -> Option<String> {
    let parsed = glib::DateTime::from_iso8601(&format!("{date}T00:00:00Z"), None).ok()?;
    // Translators: date format of the release history, see `man strftime`. For example "%e de %B de %Y".
    let formatted = parsed.format(&gettext("%e %B %Y")).ok()?;
    Some(formatted.trim().to_owned())
}

/// Collapses whitespace the way `xgettext` does when extracting metainfo strings.
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Inner markup of a `<p>` or `<li>`, keeping the inline `<em>` and `<code>` tags.
fn inline_markup(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_text() {
            out.push_str(&glib::markup_escape_text(child.text().unwrap_or_default()));
        } else if child.is_element() && matches!(child.tag_name().name(), "em" | "code") {
            let tag = child.tag_name().name();
            out.push_str(&format!("<{tag}>{}</{tag}>", inline_markup(child)));
        } else if child.is_element() {
            out.push_str(&inline_markup(child));
        }
    }
    out
}

fn translated(node: roxmltree::Node<'_, '_>) -> String {
    let source = normalize(&inline_markup(node));
    if source.is_empty() { source } else { gettext(source) }
}

fn parse_releases(xml: &str) -> Vec<Release> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Vec::new();
    };
    doc.descendants()
        .filter(|n| n.has_tag_name("release"))
        .filter_map(|release| {
            let version = release.attribute("version")?.to_owned();
            let date = release.attribute("date").map(str::to_owned);
            let mut notes = String::new();
            if let Some(description) = release.children().find(|n| n.has_tag_name("description")) {
                for block in description.children().filter(roxmltree::Node::is_element) {
                    match block.tag_name().name() {
                        "p" => notes.push_str(&format!("<p>{}</p>", translated(block))),
                        list @ ("ul" | "ol") => {
                            notes.push_str(&format!("<{list}>"));
                            for item in block.children().filter(|n| n.has_tag_name("li")) {
                                notes.push_str(&format!("<li>{}</li>", translated(item)));
                            }
                            notes.push_str(&format!("</{list}>"));
                        }
                        _ => {}
                    }
                }
            }
            Some(Release { version, date, notes })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_release_newest_first() {
        let xml = r#"<component><releases>
            <release version="0.2.0" date="2027-01-10">
              <description>
                <p>Faster   and <em>nicer</em> &amp; better.</p>
                <ul><li>One</li><li>Two <code>x</code></li></ul>
              </description>
            </release>
            <release version="0.1.0" date="2026-11-23"><description><p>First.</p></description></release>
            <release version="0.0.1"/>
          </releases></component>"#;
        let releases = parse_releases(xml);
        assert_eq!(releases.len(), 3);
        assert_eq!(releases[0].version, "0.2.0");
        assert_eq!(
            releases[0].notes,
            "<p>Faster and <em>nicer</em> &amp; better.</p><ul><li>One</li><li>Two <code>x</code></li></ul>"
        );
        assert_eq!(releases[1].notes, "<p>First.</p>");
        assert_eq!(releases[2].notes, "");
        assert_eq!(releases[2].date, None);
    }
}
