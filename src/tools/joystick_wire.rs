//! Pure argument parsing + wire building for `joystick`. Validated
//! CLIENT-SIDE for the same reason as `input_wire`: `Control_ProcessBuffer`
//! aborts the whole read batch at the first failing command.
//!
//! Mechanism (Hatari v2.6.1, verified against the tag and live): the control
//! fifo has no joystick event, and `hatari-event keydown <scancode>` goes
//! straight to `IKBD_PressSTKey`, bypassing joystick emulation. Only the
//! single-character form (`hatari-event keydown i`) walks
//! `Keymap_SimulateCharacter` → `Keymap_KeyDown` → `Joy_KeyDown` (keymap.c,
//! joy.c), which sets `nJoyKeyEmu[port]` for a port in "keys" mode. The IKBD
//! then reads it through `Joy_GetStickData` — the same path as a real stick —
//! for event packets (`$FE`/`$FF`) and the interrogate reply (`$FD`)
//! (ikbd.c `IKBD_GetJoystickData`, `IKBD_Cmd_ReturnJoystick`). The default
//! bindings (cursor keys, right Ctrl) are not reachable by a character event
//! and no command-line option rebinds them, so the tool writes a tiny config
//! file with lowercase-letter bindings and loads it at runtime with
//! `hatari-option --joy<port> keys --configfile <file>` (no reset needed;
//! `Configuration_Load` only touches keys present in the file).

use super::frames::FRAMES_MAX;
use super::input_wire::{ACTION_DOWN, ACTION_UP, EVENT_CMD, FIFO_READ_CAP, SENTINEL_HEADROOM};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoyAction {
    Set,
    Release,
}

/// A validated request. `held` is in canonical order: up, down, left, right,
/// fire (empty for `Release`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JoyPlan {
    pub port: u8,
    pub action: JoyAction,
    pub held: Vec<&'static str>,
    pub frames: Option<u32>,
}

/// Canonical control names, in binding order.
const CONTROLS: [&str; 5] = ["up", "down", "left", "right", "fire"];
/// Config-file keys for `CONTROLS` (configuration.c `configs_Joystick<N>`).
const CONFIG_KEYS: [&str; 5] = ["kUp", "kDown", "kLeft", "kRight", "kFire"];
/// Per-port bindings for `CONTROLS`. Lowercase letters only: uppercase is
/// simulated with left Shift, and `Joy_KeyDown` ignores keys under Shift.
/// Distinct per port, because `Joy_KeyDown` stops at the first port that
/// matches. While a port is in keys mode, these characters no longer reach
/// the guest keyboard through `send_key`'s character path.
pub(crate) const BINDINGS: [[char; 5]; 2] = [['t', 'g', 'f', 'h', 'r'], ['i', 'k', 'j', 'l', 'u']];

/// `"hatari-event keydown i\n"` — the longest event line.
const EVENT_LINE_MAX: usize = 23;
/// `"hatari-event keyup i\n"`.
const RELEASE_LINE: usize = 21;
/// `"hatari-option --joy1 keys --configfile "` plus the trailing newline.
const OPTION_FIXED: usize = 40;
/// Longest config path that keeps one Hatari fifo read intact in the worst
/// case: a previous `frames` call's queued release (five keyups, written
/// while paused), then this call's option line and five event lines, plus a
/// confirm sentinel — all coalesced in the pipe until the next resume.
pub(crate) const CONFIG_PATH_MAX: usize = FIFO_READ_CAP
    - SENTINEL_HEADROOM
    - CONTROLS.len() * (EVENT_LINE_MAX + RELEASE_LINE)
    - OPTION_FIXED;
const _: () = assert!(CONFIG_PATH_MAX >= 64);

pub(crate) fn parse_port(port: Option<u8>) -> Result<u8, String> {
    match port.unwrap_or(1) {
        p @ (0 | 1) => Ok(p),
        other => Err(format!("port must be 0 or 1 (got {other})")),
    }
}

pub(crate) fn parse_action(s: Option<&str>) -> Result<JoyAction, String> {
    match s {
        None => Ok(JoyAction::Set),
        Some(a) if a.eq_ignore_ascii_case("set") => Ok(JoyAction::Set),
        Some(a) if a.eq_ignore_ascii_case("release") => Ok(JoyAction::Release),
        Some(other) => Err(format!("action must be set or release (got '{other}')")),
    }
}

/// Directions as a canonical-order list. Rejects unknown names, duplicates,
/// and opposite pairs (`Joy_KeyDown` would silently drop one of them).
pub(crate) fn parse_directions(dirs: &[String]) -> Result<Vec<&'static str>, String> {
    let mut seen = [false; 4];
    for d in dirs {
        let i = CONTROLS[..4]
            .iter()
            .position(|c| c.eq_ignore_ascii_case(d))
            .ok_or_else(|| format!("direction '{d}' must be up, down, left, or right"))?;
        if seen[i] {
            return Err(format!("direction '{d}' given twice"));
        }
        seen[i] = true;
    }
    if (seen[0] && seen[1]) || (seen[2] && seen[3]) {
        return Err("opposite directions (up+down or left+right) cannot be held together".into());
    }
    Ok((0..4).filter(|&i| seen[i]).map(|i| CONTROLS[i]).collect())
}

/// Every argument check, before anything is written.
pub(crate) fn build_plan(
    port: Option<u8>,
    directions: &[String],
    fire: bool,
    action: Option<&str>,
    frames: Option<u32>,
) -> Result<JoyPlan, String> {
    let port = parse_port(port)?;
    let action = parse_action(action)?;
    let mut held = parse_directions(directions)?;
    if fire {
        held.push("fire");
    }
    if let Some(n) = frames {
        if !(1..=FRAMES_MAX).contains(&n) {
            return Err(format!("frames must be 1..={FRAMES_MAX}"));
        }
    }
    match action {
        JoyAction::Set if held.is_empty() => Err(
            "set needs at least one direction or fire=true (use action=release to center)".into(),
        ),
        JoyAction::Release if !held.is_empty() => {
            Err("release takes no directions or fire: it releases everything on the port".into())
        }
        JoyAction::Release if frames.is_some() => Err("frames applies only to action=set".into()),
        _ => Ok(JoyPlan {
            port,
            action,
            held,
            frames,
        }),
    }
}

/// The config file loaded by `option_line`: this port's bindings only.
pub(crate) fn config_text(port: u8) -> String {
    let keys = &BINDINGS[usize::from(port)];
    let mut out = format!("[Joystick{port}]\n");
    for (name, key) in CONFIG_KEYS.iter().zip(keys) {
        out.push_str(&format!("{name} = {key}\n"));
    }
    out
}

/// `hatari-option --joy<port> keys --configfile <path>`. `Change_ApplyCommandline`
/// splits on whitespace (backslash escapes it), so such paths are refused.
pub(crate) fn option_line(port: u8, path: &str) -> Result<String, String> {
    if path.chars().any(|c| c.is_whitespace() || c == '\\') {
        return Err(format!(
            "config path '{path}' contains whitespace or a backslash"
        ));
    }
    if path.len() > CONFIG_PATH_MAX {
        return Err(format!(
            "config path is longer than {CONFIG_PATH_MAX} bytes"
        ));
    }
    Ok(format!(
        "hatari-option --joy{port} keys --configfile {path}"
    ))
}

fn event(word: &str, key: char) -> String {
    format!("{EVENT_CMD} {word} {key}")
}

/// Make the port's state exactly `held`: release the rest, then press `held`.
pub(crate) fn set_lines(port: u8, held: &[&str]) -> Vec<String> {
    let keys = &BINDINGS[usize::from(port)];
    let (down, up): (Vec<_>, Vec<_>) = CONTROLS
        .iter()
        .zip(keys)
        .partition(|(name, _)| held.contains(name));
    let ups = up.into_iter().map(|(_, &k)| event(ACTION_UP, k));
    ups.chain(down.into_iter().map(|(_, &k)| event(ACTION_DOWN, k)))
        .collect()
}

pub(crate) fn release_lines(port: u8) -> Vec<String> {
    BINDINGS[usize::from(port)]
        .iter()
        .map(|&k| event(ACTION_UP, k))
        .collect()
}

/// A Hatari-side rejection: `ERROR: ` from `hatari-event`; `Error while
/// parsing argument` or `Error: ` from a bad `hatari-option` (options.c
/// `Opt_ShowError`) — the prefix `send_key`'s check does not cover.
pub(crate) fn find_hatari_error(output: &str) -> Option<&str> {
    output
        .lines()
        .find(|l| l.starts_with("ERROR: ") || l.starts_with("Error ") || l.starts_with("Error: "))
}

#[cfg(test)]
#[path = "joystick_wire_tests.rs"]
mod tests;
