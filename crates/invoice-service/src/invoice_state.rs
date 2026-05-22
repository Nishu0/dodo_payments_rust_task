//! invoice state machine.
//!
//! states: open, paid, void, uncollectible.
//! valid transitions:
//!     open -> paid           (set by the payments flow on a successful psp charge)
//!     open -> void           (manual)
//!     open -> uncollectible  (manual)
//! everything else is rejected with a 409 invalid_state_transition.

use serde::{Deserialize, Serialize};

use crate::error::ApiError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvoiceStatus {
    Open,
    Paid,
    Void,
    Uncollectible,
}

impl InvoiceStatus {
    pub fn as_db_str(&self) -> &'static str {
        match self {
            InvoiceStatus::Open => "open",
            InvoiceStatus::Paid => "paid",
            InvoiceStatus::Void => "void",
            InvoiceStatus::Uncollectible => "uncollectible",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "open" => Some(Self::Open),
            "paid" => Some(Self::Paid),
            "void" => Some(Self::Void),
            "uncollectible" => Some(Self::Uncollectible),
            _ => None,
        }
    }

    pub fn is_terminal(&self) -> bool {
        !matches!(self, InvoiceStatus::Open)
    }
}

/// guard for state transitions. returns `invalid_state_transition` (409) when
/// the transition is not on the allow list.
pub fn validate_transition(from: InvoiceStatus, to: InvoiceStatus) -> Result<(), ApiError> {
    use InvoiceStatus::*;
    let allowed = matches!(
        (from, to),
        (Open, Paid) | (Open, Void) | (Open, Uncollectible)
    );
    if allowed {
        Ok(())
    } else {
        Err(ApiError::Conflict {
            code: "invalid_state_transition",
            message: format!(
                "cannot transition invoice from {} to {}",
                from.as_db_str(),
                to.as_db_str()
            ),
            detail: Some(serde_json::json!({
                "from": from.as_db_str(),
                "to": to.as_db_str(),
            })),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use InvoiceStatus::*;

    #[test]
    fn open_transitions_are_allowed() {
        assert!(validate_transition(Open, Paid).is_ok());
        assert!(validate_transition(Open, Void).is_ok());
        assert!(validate_transition(Open, Uncollectible).is_ok());
    }

    #[test]
    fn terminal_states_cannot_transition() {
        for from in [Paid, Void, Uncollectible] {
            for to in [Open, Paid, Void, Uncollectible] {
                assert!(
                    validate_transition(from, to).is_err(),
                    "{from:?} -> {to:?} should be rejected"
                );
            }
        }
    }

    #[test]
    fn open_to_open_is_rejected() {
        assert!(validate_transition(Open, Open).is_err());
    }

    #[test]
    fn is_terminal_matches_design() {
        assert!(!Open.is_terminal());
        assert!(Paid.is_terminal());
        assert!(Void.is_terminal());
        assert!(Uncollectible.is_terminal());
    }
}
