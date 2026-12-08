//! Terminal capability evidence and lifecycle projection.
//!
//! These values describe presentation endpoint support, transport policy, and
//! local helper availability.  They deliberately contain no process probing:
//! the final application collects that evidence at its process boundary and
//! supplies it to TUI feature code.

use crate::i18n::I18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Support level of a terminal capability.
pub enum Support {
    Supported,
    Forced,
    Profiled,
    Unsupported,
    Unknown,
}

impl Support {
    /// i18n key of the compact status word used inside capability labels.
    pub const fn state_key(self) -> &'static str {
        match self {
            Self::Supported => "terminal-diagnostics-state-confirmed",
            Self::Forced => "terminal-diagnostics-state-forced",
            Self::Profiled => "terminal-diagnostics-state-profiled",
            Self::Unsupported => "terminal-diagnostics-state-unsupported",
            Self::Unknown => "terminal-diagnostics-state-unknown",
        }
    }

    /// Returns the i18n message key for this capability support status.
    pub const fn localization_key(self) -> &'static str {
        match self {
            Self::Supported => "terminal-diagnostics-status-confirmed",
            Self::Forced => "terminal-diagnostics-status-forced",
            Self::Profiled => "terminal-diagnostics-status-profiled",
            Self::Unsupported => "terminal-diagnostics-status-unsupported",
            Self::Unknown => "terminal-diagnostics-status-unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Source of a capability claim.
pub enum CapabilitySource {
    UserOverride,
    Environment,
    TerminalQuery,
    TerminalProfile,
    PlatformDefault,
    ConservativeDefault,
}

impl CapabilitySource {
    /// Returns the i18n message key for this capability evidence source.
    pub const fn localization_key(self) -> &'static str {
        match self {
            Self::UserOverride => "terminal-diagnostics-source-user",
            Self::Environment => "terminal-diagnostics-source-environment",
            Self::TerminalQuery => "terminal-diagnostics-source-terminal-query",
            Self::TerminalProfile => "terminal-diagnostics-source-profile",
            Self::PlatformDefault => "terminal-diagnostics-source-platform",
            Self::ConservativeDefault => "terminal-diagnostics-source-conservative",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Evidence for a capability claim.
pub struct CapabilityEvidence {
    /// Endpoint support is intentionally distinct from complete transport-path
    /// and local-provider availability.
    pub support: Support,
    pub source: CapabilitySource,
    pub path: CapabilityPath,
    pub provider: ProviderReadiness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Path used to probe a capability.
pub enum CapabilityPath {
    Clear,
    UserForced,
    Unverified,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Readiness of a terminal provider.
pub enum ProviderReadiness {
    NotRequired,
    Ready,
    Missing,
}

impl CapabilityEvidence {
    /// Creates `CapabilityEvidence` indicating confirmed support from `source`.
    pub const fn supported(source: CapabilitySource) -> Self {
        Self {
            support: Support::Supported,
            source,
            path: CapabilityPath::Clear,
            provider: ProviderReadiness::NotRequired,
        }
    }

    /// Creates `CapabilityEvidence` indicating profiled support from `source`.
    pub const fn profiled(source: CapabilitySource) -> Self {
        Self {
            support: Support::Profiled,
            source,
            path: CapabilityPath::Clear,
            provider: ProviderReadiness::NotRequired,
        }
    }

    /// Creates `CapabilityEvidence` indicating user-forced support from `source`.
    pub const fn forced(source: CapabilitySource) -> Self {
        Self {
            support: Support::Forced,
            source,
            path: CapabilityPath::UserForced,
            provider: ProviderReadiness::NotRequired,
        }
    }

    /// Creates `CapabilityEvidence` indicating confirmed lack of support from `source`.
    pub const fn unsupported(source: CapabilitySource) -> Self {
        Self {
            support: Support::Unsupported,
            source,
            path: CapabilityPath::Clear,
            provider: ProviderReadiness::NotRequired,
        }
    }

    /// Creates `CapabilityEvidence` indicating unknown support status from `source`.
    pub const fn unknown(source: CapabilitySource) -> Self {
        Self {
            support: Support::Unknown,
            source,
            path: CapabilityPath::Clear,
            provider: ProviderReadiness::NotRequired,
        }
    }

    /// Attaches provider readiness state to this capability evidence.
    pub const fn with_provider(self, ready: bool) -> Self {
        Self {
            provider: if ready {
                ProviderReadiness::Ready
            } else {
                ProviderReadiness::Missing
            },
            ..self
        }
    }

    /// Attaches transport path metadata to this capability evidence.
    pub const fn with_path(self, path: CapabilityPath) -> Self {
        Self { path, ..self }
    }

    /// Returns `true` if the capability is usable end-to-end given provider and path status.
    pub const fn is_operational(self) -> bool {
        !matches!(self.provider, ProviderReadiness::Missing)
            && matches!(
                self.path,
                CapabilityPath::Clear | CapabilityPath::UserForced
            )
            && matches!(
                self.support,
                Support::Supported | Support::Forced | Support::Profiled
            )
    }

    /// Whether the endpoint is known or profiled to support the feature,
    /// independent of transport policy and provider installation.
    pub const fn is_supported(self) -> bool {
        matches!(
            self.support,
            Support::Supported | Support::Forced | Support::Profiled
        )
    }

    /// Localized `status (qualifiers)` label rendered by the terminal
    /// diagnostics surfaces.
    pub fn diagnostic_label(self, i18n: &I18n) -> String {
        let status = i18n.text(self.support.state_key());
        let mut qualifiers = Vec::new();
        match self.path {
            CapabilityPath::Unverified => {
                qualifiers.push(i18n.text("terminal-diagnostics-state-path-unverified"))
            }
            CapabilityPath::Blocked => {
                qualifiers.push(i18n.text("terminal-diagnostics-state-path-blocked"))
            }
            CapabilityPath::Clear | CapabilityPath::UserForced => {}
        }
        if self.provider == ProviderReadiness::Missing
            && matches!(
                self.support,
                Support::Supported | Support::Forced | Support::Profiled
            )
        {
            qualifiers.push(i18n.text("terminal-diagnostics-state-provider-unavailable"));
        }
        if qualifiers.is_empty() {
            status
        } else {
            format!("{status} ({})", qualifiers.join("; "))
        }
    }
}

/// Alias for `CapabilityEvidence` representing a single terminal capability assessment.
pub type Capability = CapabilityEvidence;

#[derive(Debug, Clone)]
/// Detected capabilities of the terminal.
pub struct TerminalCapabilities {
    pub alternate_screen: Capability,
    pub bracketed_paste: Capability,
    pub focus_reporting: Capability,
    pub mouse_capture: Capability,
    pub keyboard_disambiguation: Capability,
    pub keyboard_alternate_keys: Capability,
    pub keyboard_event_types: Capability,
    /// Kitty protocol flag 4 (`REPORT_ALL_KEYS_AS_ESCAPE_CODES`). iTerm2 only
    /// reports Option as Alt when every key is reported through CSI u.
    pub keyboard_report_all_keys: Capability,
    pub default_color_query: Capability,
    pub clipboard_write_native: Capability,
    pub clipboard_write_osc52: Capability,
    pub clipboard_read_native: Capability,
    pub clipboard_read_osc52: Capability,
    pub kitty_rich_clipboard: Capability,
    pub iterm2_file_transfer: Capability,
    pub kitty_file_transfer: Capability,
    pub inline_images: Capability,
    pub hyperlinks: Capability,
    pub synchronized_output: Capability,
    pub window_title: Capability,
    pub terminal_notifications: Capability,
    /// OSC 9;4 (ConEmu) native progress reporting. The terminal renders a
    /// native indeterminate/determinate progress indicator in tab/taskbar
    /// chrome while the session is active.
    pub terminal_progress: Capability,
}

/// A presentation diagnostic derived from terminal evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalDiagnostic {
    pub code: &'static str,
    pub message: String,
}

impl TerminalCapabilities {
    /// Project detailed evidence into the compact terminal-mode contract used
    /// by the lifecycle state machine.
    pub fn lifecycle_capabilities(&self) -> crate::terminal_lifecycle::LifecycleCapabilities {
        crate::terminal_lifecycle::LifecycleCapabilities {
            alternate_screen: self.alternate_screen.is_operational(),
            bracketed_paste: self.bracketed_paste.is_operational(),
            focus_reporting: self.focus_reporting.is_operational(),
            mouse_capture: self.mouse_capture.is_operational(),
            keyboard_disambiguation: self.keyboard_disambiguation.is_operational(),
            keyboard_alternate_keys: self.keyboard_alternate_keys.is_operational(),
            keyboard_event_types: self.keyboard_event_types.is_operational(),
            keyboard_report_all_keys: self.keyboard_report_all_keys.is_operational(),
        }
    }
}
