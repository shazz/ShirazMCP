//! `joystick` — hold an emulated ST joystick (port 0/1) over the control
//! fifo, so the IKBD emits real joystick packets. Mechanism and its limits:
//! see `joystick_wire`. Same state handling as `send_key`: Running confirms,
//! Paused queues, `frames: N` composes with the ADR-15 managed frame-runner.

use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::{tool, tool_router, ErrorData as McpError};
use schemars::JsonSchema;
use serde::Deserialize;

use super::frames;
use super::input::{require_live, write_all};
use super::joystick_out::{base_output, check_no_error_lines, frames_output};
use super::joystick_wire::{self as wire, JoyAction, JoyPlan};
use super::managed;
use super::{to_mcp, HatariServer};
use crate::error::Error;
use crate::session::AnySession;

pub use super::joystick_out::JoystickOutput;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct JoystickArgs {
    /// ST joystick port: 1 (default, the game port) or 0 (the mouse port —
    /// the guest only gets port-0 packets after it switches the IKBD out of
    /// mouse mode).
    pub port: Option<u8>,
    /// Directions to hold: any of up, down, left, right (no duplicates, not
    /// up+down or left+right).
    pub directions: Option<Vec<String>>,
    /// Hold the fire button too. Default false.
    pub fire: Option<bool>,
    /// "set" (default): the port's state becomes exactly directions+fire,
    /// held across calls until the next set/release. "release": center the
    /// stick and let go of fire.
    pub action: Option<String>,
    /// set only: run exactly N VBL frames (1..=5000) with the state held, end
    /// PAUSED, then queue the release. Press and release each land at
    /// Hatari's first fifo poll of a run, so the hold is N frames shifted by
    /// up to one poll, not cycle-exact; the release takes effect on the next
    /// resume/run_frames/joystick call.
    pub frames: Option<u32>,
    /// Wait budget for the frames run, ms; default as run_frames.
    pub timeout_ms: Option<u64>,
}

#[tool_router(router = joystick_router, vis = "pub(crate)")]
impl HatariServer {
    #[tool(
        name = "joystick",
        description = "Hold the emulated ST joystick so the IKBD sends real \
                       joystick packets ($FF/$FE events, $FD interrogate \
                       replies). port: 1 (default) or 0. directions: any of \
                       up/down/left/right (no opposite pairs). fire: bool. \
                       action: set (default; the port's state becomes \
                       exactly directions+fire and stays held across calls) \
                       or release (center + fire up). frames: N (set only) \
                       freezes, runs exactly N VBL frames with the state \
                       held (lands at the first fifo poll, so ~N frames, not \
                       cycle-exact), ends PAUSED and queues the release for \
                       the next resume/run_frames/joystick call \
                       (joystick(..., frames) then screenshot). Without \
                       frames: a Running session gets the state within one \
                       main-loop iteration; a Paused session queues it \
                       (queued=true). Works by putting the port in Hatari's \
                       keyboard-joystick mode, bound to letters (port 1: \
                       i/k/j/l up/down/left/right, u fire; port 0: t/g/f/h, \
                       r fire): from the first call on, those letters sent \
                       as send_key characters steer the stick instead of \
                       typing (scancodes still type)."
    )]
    pub async fn joystick(
        &self,
        Parameters(a): Parameters<JoystickArgs>,
    ) -> Result<Json<JoystickOutput>, McpError> {
        let plan = build_plan(&a)?;
        let mut guard = self.session.lock().await;
        require_live(&guard)?;
        let mut sent = vec![prepare_config(&mut guard, plan.port).await?];
        sent.extend(match plan.action {
            JoyAction::Set => wire::set_lines(plan.port, &plan.held),
            JoyAction::Release => wire::release_lines(plan.port),
        });
        let out = base_output(&plan, sent);
        if let Some(n) = plan.frames {
            return with_frames(&mut guard, out, n, a.timeout_ms)
                .await
                .map(Json);
        }
        write_all(&mut guard, &out.sent).await?;
        if matches!(*guard, AnySession::Paused(_)) {
            return Ok(Json(JoystickOutput {
                queued: true,
                ..out
            }));
        }
        confirm_running(&mut guard).await?;
        Ok(Json(JoystickOutput {
            state: "running".to_string(),
            ..out
        }))
    }
}

fn invalid(msg: String) -> McpError {
    McpError::invalid_params(msg, None)
}

fn build_plan(a: &JoystickArgs) -> Result<JoyPlan, McpError> {
    let dirs = a.directions.as_deref().unwrap_or(&[]);
    let fire = a.fire.unwrap_or(false);
    wire::build_plan(a.port, dirs, fire, a.action.as_deref(), a.frames).map_err(invalid)
}

/// Write this port's bindings to `<work_dir>/joystick<port>.cfg` and return
/// the option line that loads them. Re-sent on every call: idempotent, and
/// it survives a restarted session without any server-side state.
async fn prepare_config(guard: &mut AnySession, port: u8) -> Result<String, McpError> {
    let proc = guard
        .process_mut()
        .ok_or_else(|| to_mcp(Error::Session("no live session".to_string())))?;
    let path = proc.config().work_dir.join(format!("joystick{port}.cfg"));
    let text = path
        .to_str()
        .ok_or_else(|| invalid("work_dir is not valid UTF-8".to_string()))?;
    let line = wire::option_line(port, text).map_err(invalid)?;
    tokio::fs::write(&path, wire::config_text(port))
        .await
        .map_err(|e| to_mcp(Error::from(e)))?;
    Ok(line)
}

/// One confirm round-trip proves the batch was consumed; scan for a
/// Hatari-side rejection (an aborted batch drops the events behind it).
async fn confirm_running(guard: &mut AnySession) -> Result<(), McpError> {
    let proc = guard
        .process_mut()
        .ok_or_else(|| to_mcp(Error::Session("no live session".to_string())))?;
    let confirm = proc.debug("evaluate pc").await.map_err(to_mcp)?;
    check_no_error_lines(&confirm)
}

/// freeze → queue the state → run exactly `n` VBL frames → queue the release.
async fn with_frames(
    guard: &mut AnySession,
    out: JoystickOutput,
    n: u32,
    timeout_ms: Option<u64>,
) -> Result<JoystickOutput, McpError> {
    let timeout = timeout_ms.unwrap_or_else(|| frames::default_timeout(n));
    managed::ensure_paused(guard).await.map_err(to_mcp)?;
    let vbl_before = frames::current_vbl(guard).await?;
    frames::check_vbl_headroom(vbl_before, n)?;
    write_all(guard, &out.sent).await?;
    let condition = frames::vbl_condition(vbl_before, n);
    let fire = managed::run_to_breakpoint(guard, &condition, timeout).await;
    // Released on every path (fired, timed out, or error): a failed hold
    // must not leave the stick stuck. The run's error wins over the release's.
    let release = write_all(guard, &wire::release_lines(out.port)).await;
    let fire = fire.map_err(to_mcp)?;
    release?;
    frames_output(out, n, fire)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(dirs: &[&str], fire: Option<bool>, action: Option<&str>) -> JoystickArgs {
        JoystickArgs {
            port: None,
            directions: Some(dirs.iter().map(|s| s.to_string()).collect()),
            fire,
            action: action.map(str::to_string),
            frames: None,
            timeout_ms: None,
        }
    }

    #[test]
    fn build_plan_maps_absent_fields_to_defaults() {
        let a = JoystickArgs {
            directions: None,
            ..args(&[], Some(true), None)
        };
        let p = build_plan(&a).unwrap();
        assert_eq!(
            (p.port, p.action, p.held),
            (1, JoyAction::Set, vec!["fire"])
        );
    }

    #[test]
    fn build_plan_rejects_as_invalid_params() {
        let err = build_plan(&args(&["up", "down"], None, None)).unwrap_err();
        assert_eq!(err.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(err.message.contains("opposite"));
    }
}
