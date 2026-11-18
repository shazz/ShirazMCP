//! Output side of `joystick`: `JoystickOutput` and its builders, split out
//! of `joystick.rs` (the `cheat_out.rs` precedent) to stay under the
//! file-size ceiling. Pure: no session access.

use rmcp::ErrorData as McpError;
use schemars::JsonSchema;
use serde::Serialize;

use super::joystick_wire::{self as wire, JoyPlan};
use super::managed::Fire;
use super::watch_wire::cap_output_tail;
use crate::types::Addr;

#[derive(Debug, Serialize, JsonSchema)]
pub struct JoystickOutput {
    pub port: u8,
    /// What this call held, canonical order, e.g. ["up", "fire"]; empty for release.
    pub held: Vec<String>,
    /// Canonical lines as written: the config option line, then the events.
    pub sent: Vec<String>,
    /// true iff the session is paused and no frames were requested: the lines
    /// sit in the fifo and take effect on the next resume/run_frames.
    pub queued: bool,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames_requested: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames_completed: Option<bool>,
    /// frames only: true when the release sits queued in the fifo (session
    /// paused), false when it was written to a running session (timeout).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_queued: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

pub(crate) fn base_output(plan: &JoyPlan, sent: Vec<String>) -> JoystickOutput {
    JoystickOutput {
        port: plan.port,
        held: plan.held.iter().map(|s| s.to_string()).collect(),
        sent,
        queued: false,
        state: "paused".to_string(),
        frames_requested: None,
        frames_completed: None,
        release_queued: None,
        pc: None,
        output: None,
    }
}

pub(crate) fn check_no_error_lines(output: &str) -> Result<(), McpError> {
    match wire::find_hatari_error(output) {
        Some(line) => Err(McpError::invalid_params(
            format!("hatari rejected a joystick line: {line}"),
            None,
        )),
        None => Ok(()),
    }
}

pub(crate) fn frames_output(
    out: JoystickOutput,
    n: u32,
    fire: Fire,
) -> Result<JoystickOutput, McpError> {
    let out = JoystickOutput {
        frames_requested: Some(n),
        ..out
    };
    match fire {
        Fire::TimedOut => Ok(JoystickOutput {
            state: "running".to_string(),
            frames_completed: Some(false),
            release_queued: Some(false),
            ..out
        }),
        Fire::Fired { pc, output, ours } => {
            check_no_error_lines(&output)?;
            Ok(JoystickOutput {
                frames_completed: Some(ours),
                release_queued: Some(true),
                pc: Some(Addr::new(pc).to_string()),
                output: Some(cap_output_tail(output)),
                ..out
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_no_error_lines_catches_option_rejection() {
        let out = "Error while parsing argument \"x\" for option \"--configfile\":";
        assert!(check_no_error_lines(out).is_err());
        assert!(check_no_error_lines("- '--joy1'\n- 'keys'").is_ok());
    }
}
