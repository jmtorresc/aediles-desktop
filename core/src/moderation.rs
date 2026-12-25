//! Moderación: los términos de uso que hay que aceptar antes de escribir, las denuncias de
//! contenido y de personas, y a quién se le puede ofrecer bloquear.

use serde_json::{Value, json};

use crate::model::{Id, Me, ServerConfig};

/// Longitud máxima de los detalles de una denuncia (la que admite la API).
pub const MAX_DETAILS: usize = 2000;

/// Si hay que aceptar los términos de uso antes de seguir: el servidor los tiene (da su versión
/// en `/config`) y la cuenta dice expresamente que no los ha aceptado. Con un servidor anterior,
/// o mientras no se sabe, no se pide nada.
pub fn terms_pending(config: Option<&ServerConfig>, me: Option<&Me>) -> bool {
    config.is_some_and(|c| c.terms_version.as_deref().is_some_and(|v| !v.is_empty()))
        && me.is_some_and(|me| me.terms_accepted == Some(false))
}

/// Motivo de una denuncia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Spam,
    Harassment,
    Hate,
    Sexual,
    Violence,
    Illegal,
    Other,
}

impl Reason {
    /// En el orden en que se ofrecen.
    pub const ALL: [Reason; 7] = [
        Reason::Spam,
        Reason::Harassment,
        Reason::Hate,
        Reason::Sexual,
        Reason::Violence,
        Reason::Illegal,
        Reason::Other,
    ];

    /// Clave del motivo en la API.
    pub fn key(self) -> &'static str {
        match self {
            Reason::Spam => "spam",
            Reason::Harassment => "harassment",
            Reason::Hate => "hate",
            Reason::Sexual => "sexual",
            Reason::Violence => "violence",
            Reason::Illegal => "illegal",
            Reason::Other => "other",
        }
    }
}

/// Qué se denuncia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectKind {
    Card,
    Comment,
    Attachment,
    Board,
    User,
}

impl SubjectKind {
    /// Clave del tipo en la API.
    pub fn key(self) -> &'static str {
        match self {
            SubjectKind::Card => "card",
            SubjectKind::Comment => "comment",
            SubjectKind::Attachment => "attachment",
            SubjectKind::Board => "board",
            SubjectKind::User => "user",
        }
    }
}

/// Una denuncia lista para enviar (`POST /reports`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub kind: SubjectKind,
    pub subject_id: Id,
    pub reason: Reason,
    pub details: String,
}

impl Report {
    /// Cuerpo de la petición: los detalles van sin espacios alrededor, recortados al máximo que
    /// admite la API y solo si dicen algo.
    pub fn body(&self) -> Value {
        let mut body = json!({
            "subject_type": self.kind.key(),
            "subject_id": self.subject_id,
            "reason": self.reason.key(),
        });
        let details: String = self.details.trim().chars().take(MAX_DETAILS).collect();
        if !details.is_empty() {
            body["details"] = json!(details);
        }
        body
    }
}

/// A quién se puede bloquear o denunciar como persona: a alguien conocido que no sea uno mismo
/// (el autor de un comentario puede haber borrado su cuenta).
pub fn can_act_on(me: Option<&str>, user_id: Option<&str>) -> bool {
    match (me, user_id) {
        (Some(me), Some(user)) => !user.is_empty() && me != user,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(version: Option<&str>) -> ServerConfig {
        serde_json::from_value(json!({
            "realtime": { "key": "k", "host": "h", "port": 443, "scheme": "https" }, "terms_version": version,
        }))
        .unwrap()
    }

    fn me(extra: Value) -> Me {
        let mut value = json!({ "id": "u1", "name": "Ana", "username": "ana", "email": "ana@x.test" });
        value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn asks_for_the_terms_only_when_the_server_has_them_and_the_account_has_not_accepted() {
        let pending = me(json!({ "terms_accepted": false }));
        let accepted = me(json!({ "terms_accepted": true }));
        assert!(terms_pending(Some(&config(Some("2026-12-25"))), Some(&pending)));
        assert!(!terms_pending(Some(&config(Some("2026-12-25"))), Some(&accepted)));
        // Un servidor anterior: ni versión en la configuración ni el dato en el perfil
        assert!(!terms_pending(Some(&config(None)), Some(&me(json!({})))));
        assert!(!terms_pending(Some(&config(None)), Some(&pending)));
        assert!(!terms_pending(Some(&config(Some(""))), Some(&pending)));
        // Un perfil guardado antes de que hubiera términos no dice nada: no se pide hasta saberlo
        assert!(!terms_pending(Some(&config(Some("2026-12-25"))), Some(&me(json!({})))));
        // Sin configuración (sin conexión) o sin perfil, tampoco
        assert!(!terms_pending(None, Some(&pending)));
        assert!(!terms_pending(Some(&config(Some("2026-12-25"))), None));
    }

    #[test]
    fn reads_the_terms_and_the_blocked_people_of_the_profile() {
        let profile = me(json!({ "terms_accepted": true, "blocked_user_ids": ["u2", "u3"] }));
        assert_eq!(profile.terms_accepted, Some(true));
        assert_eq!(profile.blocked_user_ids, ["u2", "u3"]);
        let old = me(json!({ "blocked_user_ids": null }));
        assert_eq!(old.terms_accepted, None);
        assert!(old.blocked_user_ids.is_empty());
        // Se guarda con el perfil y se lee igual
        let saved: Me = serde_json::from_str(&serde_json::to_string(&profile).unwrap()).unwrap();
        assert_eq!(saved, profile);
    }

    #[test]
    fn builds_the_report_the_api_expects() {
        let report = Report {
            kind: SubjectKind::Comment,
            subject_id: "c1".into(),
            reason: Reason::Harassment,
            details: "  Insulta a todo el equipo.\n".into(),
        };
        assert_eq!(
            report.body(),
            json!({ "subject_type": "comment", "subject_id": "c1", "reason": "harassment",
                "details": "Insulta a todo el equipo." })
        );
        // Sin detalles no se envía el campo, y los largos se recortan por caracteres, no por bytes
        let bare = Report { details: "   ".into(), reason: Reason::Other, kind: SubjectKind::User, ..report.clone() };
        assert_eq!(bare.body(), json!({ "subject_type": "user", "subject_id": "c1", "reason": "other" }));
        let long = Report { details: "ñ".repeat(MAX_DETAILS + 50), ..report };
        assert_eq!(long.body()["details"].as_str().unwrap().chars().count(), MAX_DETAILS);
    }

    #[test]
    fn names_reasons_and_subjects_as_the_api_does() {
        let reasons: Vec<&str> = Reason::ALL.iter().map(|r| r.key()).collect();
        assert_eq!(reasons, ["spam", "harassment", "hate", "sexual", "violence", "illegal", "other"]);
        let kinds =
            [SubjectKind::Card, SubjectKind::Comment, SubjectKind::Attachment, SubjectKind::Board, SubjectKind::User];
        assert_eq!(kinds.map(SubjectKind::key), ["card", "comment", "attachment", "board", "user"]);
    }

    #[test]
    fn offers_blocking_only_for_someone_else() {
        assert!(can_act_on(Some("u1"), Some("u2")));
        assert!(!can_act_on(Some("u1"), Some("u1")), "a uno mismo no");
        assert!(!can_act_on(Some("u1"), None), "autor desconocido (cuenta borrada)");
        assert!(!can_act_on(Some("u1"), Some("")));
        assert!(!can_act_on(None, Some("u2")));
    }
}
