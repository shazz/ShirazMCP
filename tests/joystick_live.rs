//! Live behavioral checks for `joystick`, driven through the PUBLIC tool
//! surface — same session-bootstrap and cleanup shape as
//! `tests/send_key_live.rs`. The guest-visible proof is Hatari's
//! `acia` trace: each `acia ikbd read fffc02 rdr=0x..` line is a byte the
//! 68000 actually read from the IKBD ACIA, so a `$FF` header followed by the
//! direction byte is a real joystick-1 packet. Needs `DISPLAY`, hatari, and
//! the MJJ tree — `#[ignore]`d; run with
//! `DISPLAY=:0 cargo test --test joystick_live -- --ignored --test-threads=1`.
//!
//! Do NOT run this against a session another agent/process may be using.

// [clippy::unwrap_used] this whole binary is test code (see
// tests/analyze_live.rs for the same rationale) — a panic on unexpected
// shape/timeout against a real Hatari session is the correct failure mode.
#![allow(clippy::unwrap_used, reason = "integration test, not library code")]

use std::process::Command;

use rmcp::handler::server::wrapper::Parameters;

use shiraz_mcp::session::HatariConfig;
use shiraz_mcp::tools::debugger::DebugArgs;
use shiraz_mcp::tools::frames::RunFramesArgs;
use shiraz_mcp::tools::joystick::JoystickArgs;
use shiraz_mcp::tools::lifecycle::StartArgs;
use shiraz_mcp::tools::HatariServer;

/// Same placeholder/override convention as `tests/send_key_live.rs`.
fn test_hd() -> String {
    std::env::var("SHIRAZMCP_TEST_HD").unwrap_or_else(|_| "/path/to/projects/MJJ/build".to_string())
}

fn mjj_config(name: &str) -> HatariConfig {
    HatariConfig {
        harddrive: Some(test_hd().into()),
        work_dir: format!("/tmp/shiraz-mcp-joystick-live-{name}").into(),
        // Real speed: the `acia` trace is per-register-access, and a
        // fast-forwarded TOS fills hundreds of MB of log the session tail
        // must then read through.
        fast_forward: false,
        ..HatariConfig::default()
    }
}

async fn start(server: &HatariServer) {
    server
        .start(Parameters(StartArgs::default()))
        .await
        .unwrap();
}

async fn stop(server: &HatariServer) {
    server.stop().await.unwrap();
}

fn assert_no_orphan_hatari() {
    let status = Command::new("pgrep")
        .args(["-x", "hatari"])
        .status()
        .unwrap();
    assert!(
        !status.success(),
        "an orphan hatari process survived stop()"
    );
}

async fn debug(server: &HatariServer, cmd: &str) {
    let args = DebugArgs {
        cmd: cmd.to_string(),
        timeout_ms: None,
    };
    server.debug(Parameters(args)).await.unwrap();
}

async fn run_frames(server: &HatariServer, frames: u32) {
    let args = RunFramesArgs {
        frames,
        timeout_ms: None,
    };
    assert!(
        server
            .run_frames(Parameters(args))
            .await
            .unwrap()
            .0
            .completed
    );
}

fn joy(dirs: &[&str], action: Option<&str>, frames: Option<u32>) -> JoystickArgs {
    JoystickArgs {
        port: None,
        directions: Some(dirs.iter().map(|s| s.to_string()).collect()),
        fire: None,
        action: action.map(str::to_string),
        frames,
        timeout_ms: None,
    }
}

/// Bytes the guest read from the IKBD ACIA, in order (log may hold NULs if
/// it was truncated by someone else — read lossily).
fn acia_reads(config: &HatariConfig) -> Vec<u8> {
    let raw = std::fs::read(config.log_path()).unwrap();
    String::from_utf8_lossy(&raw)
        .lines()
        .filter_map(|l| l.split("rdr=0x").nth(1))
        .filter_map(|v| u8::from_str_radix(&v[..2], 16).ok())
        .collect()
}

fn contains_packet(reads: &[u8], header: u8, data: u8) -> bool {
    reads.windows(2).any(|w| w == [header, data])
}

/// Hold up for 5 frames: the guest reads `$FF $01`; the queued release lands
/// on the next run and the guest reads `$FF $00`.
#[tokio::test]
#[ignore = "needs DISPLAY, hatari, and the MJJ tree"]
async fn joystick_up_for_frames_reaches_the_guest_then_releases() {
    let config = mjj_config("frames");
    let server = HatariServer::new(config.clone());
    start(&server).await;
    run_frames(&server, 50).await;
    debug(&server, "trace acia").await;

    let out = server
        .joystick(Parameters(joy(&["up"], None, Some(5))))
        .await
        .unwrap()
        .0;
    assert_eq!(out.frames_completed, Some(true));
    assert_eq!(out.release_queued, Some(true));
    assert_eq!(out.state, "paused");
    assert!(
        contains_packet(&acia_reads(&config), 0xff, 0x01),
        "no $FF $01 packet"
    );

    run_frames(&server, 5).await;
    assert!(
        contains_packet(&acia_reads(&config), 0xff, 0x00),
        "no $FF $00 release"
    );

    debug(&server, "trace none").await;
    stop(&server).await;
    assert_no_orphan_hatari();
}

/// Running session: set holds across calls (`$FF $08`), release centers it.
#[tokio::test]
#[ignore = "needs DISPLAY, hatari, and the MJJ tree"]
async fn joystick_set_then_release_on_running_session() {
    let config = mjj_config("running");
    let server = HatariServer::new(config.clone());
    start(&server).await;
    run_frames(&server, 50).await;
    debug(&server, "trace acia").await;
    server.resume().await.unwrap();

    let set = server
        .joystick(Parameters(joy(&["right"], None, None)))
        .await
        .unwrap()
        .0;
    assert_eq!((set.state.as_str(), set.queued), ("running", false));
    // Let a few frames pass so the IKBD samples the held state.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let rel = server
        .joystick(Parameters(joy(&[], Some("release"), None)))
        .await
        .unwrap()
        .0;
    assert!(rel.held.is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    server.pause().await.unwrap();

    let reads = acia_reads(&config);
    assert!(contains_packet(&reads, 0xff, 0x08), "no $FF $08 packet");
    assert!(contains_packet(&reads, 0xff, 0x00), "no $FF $00 release");

    debug(&server, "trace none").await;
    stop(&server).await;
    assert_no_orphan_hatari();
}

/// Back-to-back `frames` calls (the GP 500 steering loop): the first call's
/// queued release coalesces with the second call's batch in the fifo. A
/// one-frame hold must still reach the guest, and the second state ($04,
/// left) must arrive intact after the first ($01, up).
#[tokio::test]
#[ignore = "needs DISPLAY, hatari, and the MJJ tree"]
async fn joystick_back_to_back_one_frame_holds_both_reach_the_guest() {
    let config = mjj_config("stacked");
    let server = HatariServer::new(config.clone());
    start(&server).await;
    run_frames(&server, 50).await;
    debug(&server, "trace acia").await;

    let up = server
        .joystick(Parameters(joy(&["up"], None, Some(1))))
        .await
        .unwrap()
        .0;
    assert_eq!(up.frames_completed, Some(true));
    let left = server
        .joystick(Parameters(joy(&["left"], None, Some(1))))
        .await
        .unwrap()
        .0;
    assert_eq!(left.frames_completed, Some(true));
    run_frames(&server, 2).await;

    let reads = acia_reads(&config);
    let pos = |data: u8| reads.windows(2).position(|w| w == [0xff, data]);
    let (p_up, p_left) = (
        pos(0x01).expect("no $FF $01"),
        pos(0x04).expect("no $FF $04"),
    );
    assert!(p_up < p_left, "up must precede left");
    assert!(
        reads[p_left..].windows(2).any(|w| w == [0xff, 0x00]),
        "no final release"
    );

    debug(&server, "trace none").await;
    stop(&server).await;
    assert_no_orphan_hatari();
}
