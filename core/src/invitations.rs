//! Invitaciones a un tablero (docs/notificaciones.md#invitaciones): a quién, en un solo campo, y en
//! qué está la de un aviso.

use jiff::Timestamp;

use crate::model::{BoardMember, Notification};

/// A quién se invita: un correo o un nombre de usuario de Aediles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invitee {
    Email(String),
    Username(String),
}

impl Invitee {
    /// Lo que hay escrito: `ana@example.org` es un correo; `@ana` o `ana`, un nombre de usuario.
    pub fn parse(text: &str) -> Option<Invitee> {
        let text = text.trim();
        if let Some((user, domain)) = text.split_once('@').filter(|(user, _)| !user.is_empty()) {
            let valid = !domain.is_empty() && !domain.contains('@') && !text.contains(char::is_whitespace);
            return valid.then(|| Invitee::Email(format!("{user}@{domain}")));
        }
        let username = text.strip_prefix('@').unwrap_or(text).to_ascii_lowercase();
        let valid = (3..=32).contains(&username.len())
            && username.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        valid.then_some(Invitee::Username(username))
    }
}

/// Lo que ha pasado al invitar: quien ya es del espacio de trabajo entra sin invitación.
#[derive(Debug, Clone, PartialEq)]
pub enum Invited {
    Sent,
    Added(BoardMember),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitationState {
    Pending,
    Accepted,
    Declined,
    /// Retirada por quien invitó, o sustituida por otra más nueva.
    Revoked,
    Expired,
}

impl Notification {
    /// En qué está la invitación del aviso; `None` si no es de una invitación.
    pub fn invitation_state(&self, now: Timestamp) -> Option<InvitationState> {
        let invitation = self.invitation.as_ref()?;
        Some(match invitation.status.as_str() {
            "pending" if invitation.expires_at.parse::<Timestamp>().is_ok_and(|at| at > now) => {
                InvitationState::Pending
            }
            "pending" => InvitationState::Expired,
            "accepted" => InvitationState::Accepted,
            "declined" => InvitationState::Declined,
            _ => InvitationState::Revoked,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tells_an_email_from_a_username() {
        let email = |t: &str| Some(Invitee::Email(t.into()));
        let username = |t: &str| Some(Invitee::Username(t.into()));
        assert_eq!(Invitee::parse(" ana@example.org "), email("ana@example.org"));
        assert_eq!(Invitee::parse("@Ana_Garcia"), username("ana_garcia"));
        assert_eq!(Invitee::parse("ana_garcia"), username("ana_garcia"));
        let long = "a".repeat(33);
        for text in ["", "@", "@an", "ana garcia", "ana@", "@ana@example.org", "ana.garcia", "a b@example.org", &long] {
            assert_eq!(Invitee::parse(text), None, "«{text}»");
        }
    }

    #[test]
    fn an_invitation_is_pending_until_it_is_answered_or_expires() {
        let now: Timestamp = "2026-12-22T10:00:00Z".parse().unwrap();
        let state = |status: &str, expires_at: &str| {
            let notification: Notification = serde_json::from_value(json!({
                "id": "n1", "type": "board.invited", "actor": { "id": "u1", "name": "Ana" },
                "invitation": { "id": "i1", "target_name": "Obra", "role": "member", "status": status, "expires_at": expires_at }
            }))
            .unwrap();
            notification.invitation_state(now)
        };
        assert_eq!(state("pending", "2026-12-29T10:00:00+00:00"), Some(InvitationState::Pending));
        assert_eq!(state("pending", "2026-12-22T09:59:00+00:00"), Some(InvitationState::Expired));
        assert_eq!(state("accepted", "2026-12-22T09:59:00+00:00"), Some(InvitationState::Accepted));
        assert_eq!(state("revoked", "2026-12-29T10:00:00+00:00"), Some(InvitationState::Revoked));
        let other: Notification = serde_json::from_value(json!({ "id": "n2", "type": "card.mention" })).unwrap();
        assert_eq!(other.invitation_state(now), None);
    }
}
