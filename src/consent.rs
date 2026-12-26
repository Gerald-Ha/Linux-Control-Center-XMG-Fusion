// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Central hardware-write consent gate.
//!
//! Safety acknowledgement, read-only mode, helper availability, hardware
//! availability/fault state are evaluated before consent is requested. A
//! missing or outdated productive consent is the only condition that opens
//! the hardware-control consent dialog. Consent never replaces pkexec/polkit
//! authentication and never bypasses any other safety check.

use crate::model::BackendError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteGateDecision {
    Allow,
    ConsentRequired,
    Blocked(BackendError),
}

/// Evaluate whether a hardware write may start, needs user consent first, or
/// is blocked by a non-consent safety precondition.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_write_gate(
    safety_accepted: bool,
    read_only: bool,
    productive: bool,
    consent_valid: bool,
    helper_present: bool,
    supported: bool,
    available: bool,
    fault: bool,
) -> WriteGateDecision {
    if !safety_accepted || read_only {
        return WriteGateDecision::Blocked(BackendError::ReadOnlyMode);
    }
    if productive && !helper_present {
        return WriteGateDecision::Blocked(BackendError::PrivilegedHelperRequired);
    }
    if !supported {
        return WriteGateDecision::Blocked(BackendError::UnsupportedHardware);
    }
    if !available {
        return WriteGateDecision::Blocked(BackendError::HardwareUnavailable);
    }
    if fault {
        return WriteGateDecision::Blocked(BackendError::FaultDetected);
    }
    if productive && !consent_valid {
        return WriteGateDecision::ConsentRequired;
    }
    WriteGateDecision::Allow
}

/// Version-bound consent validation kept internal to the application logic.
pub fn consent_version_valid(stored: Option<&str>, required: &str) -> bool {
    stored == Some(required)
}

/// Holds at most one deferred hardware action while the consent dialog is open.
/// `take_resume` consumes it exactly once (no duplicate hardware commands);
/// rejection clears it without executing anything.
#[derive(Debug)]
pub struct ConsentController<T> {
    resume: Option<T>,
}

impl<T> Default for ConsentController<T> {
    fn default() -> Self {
        Self { resume: None }
    }
}

impl<T> ConsentController<T> {
    pub fn defer(&mut self, action: T) {
        self.resume = Some(action);
    }
    pub fn take_resume(&mut self) -> Option<T> {
        self.resume.take()
    }
    pub fn reject(&mut self) {
        self.resume = None;
    }
    pub fn is_waiting(&self) -> bool {
        self.resume.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn gate(
        safety: bool,
        read_only: bool,
        productive: bool,
        consent: bool,
        helper: bool,
        supported: bool,
        available: bool,
        fault: bool,
    ) -> WriteGateDecision {
        evaluate_write_gate(
            safety, read_only, productive, consent, helper, supported, available, fault,
        )
    }

    #[test]
    fn first_install_without_consent_requests_consent_only_after_other_preconditions() {
        assert_eq!(
            gate(true, false, true, false, true, true, true, false),
            WriteGateDecision::ConsentRequired
        );
        assert_eq!(
            gate(true, false, true, false, false, true, true, false),
            WriteGateDecision::Blocked(BackendError::PrivilegedHelperRequired)
        );
        assert_eq!(
            gate(true, false, true, false, true, false, true, false),
            WriteGateDecision::Blocked(BackendError::UnsupportedHardware)
        );
        assert_eq!(
            gate(true, false, true, false, true, true, false, false),
            WriteGateDecision::Blocked(BackendError::HardwareUnavailable)
        );
        assert_eq!(
            gate(true, false, true, false, true, true, true, true),
            WriteGateDecision::Blocked(BackendError::FaultDetected)
        );
    }

    #[test]
    fn valid_consent_allows_write_and_invalid_or_old_consent_requires_it() {
        assert_eq!(
            gate(true, false, true, true, true, true, true, false),
            WriteGateDecision::Allow
        );
        assert_eq!(
            gate(true, false, true, false, true, true, true, false),
            WriteGateDecision::ConsentRequired
        );
        assert!(consent_version_valid(Some("current"), "current"));
        assert!(!consent_version_valid(None, "current"));
        assert!(!consent_version_valid(Some("old-version"), "current"));
        assert!(!consent_version_valid(Some(""), "current"));
    }

    #[test]
    fn read_only_and_missing_safety_ack_never_open_consent_dialog() {
        // Read-only mode blocks before consent, so read-only actions never prompt.
        assert_eq!(
            gate(true, true, true, false, true, true, true, false),
            WriteGateDecision::Blocked(BackendError::ReadOnlyMode)
        );
        assert_eq!(
            gate(false, false, true, false, true, true, true, false),
            WriteGateDecision::Blocked(BackendError::ReadOnlyMode)
        );
        // Mock/offline mode never asks for productive consent.
        assert_eq!(
            gate(true, false, false, false, false, true, true, false),
            WriteGateDecision::Allow
        );
    }

    #[test]
    fn acceptance_resumes_exactly_once_and_rejection_discards_action() {
        let mut controller: ConsentController<&'static str> = ConsentController::default();
        controller.defer("fan-apply");
        assert!(controller.is_waiting());
        let mut executed = Vec::new();
        if let Some(action) = controller.take_resume() {
            executed.push(action);
        }
        // A second accept/double click cannot replay the action.
        if let Some(action) = controller.take_resume() {
            executed.push(action);
        }
        assert_eq!(executed, vec!["fan-apply"]);
        assert!(!controller.is_waiting());

        controller.defer("battery-apply");
        controller.reject();
        assert!(!controller.is_waiting());
        assert!(controller.take_resume().is_none());
    }
}
