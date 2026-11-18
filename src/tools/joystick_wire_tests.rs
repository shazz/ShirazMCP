use super::*;

fn dirs(d: &[&str]) -> Vec<String> {
    d.iter().map(|s| s.to_string()).collect()
}

fn plan(
    d: &[&str],
    fire: bool,
    action: Option<&str>,
    frames: Option<u32>,
) -> Result<JoyPlan, String> {
    build_plan(None, &dirs(d), fire, action, frames)
}

#[test]
fn port_defaults_to_one_and_rejects_others() {
    assert_eq!(parse_port(None), Ok(1));
    assert_eq!(parse_port(Some(0)), Ok(0));
    assert_eq!(parse_port(Some(1)), Ok(1));
    assert!(parse_port(Some(2)).is_err());
}

#[test]
fn action_default_and_reject() {
    assert_eq!(parse_action(None), Ok(JoyAction::Set));
    assert_eq!(parse_action(Some("RELEASE")), Ok(JoyAction::Release));
    assert!(parse_action(Some("hold")).is_err());
}

#[test]
fn directions_are_canonicalized() {
    assert_eq!(
        parse_directions(&dirs(&["Right", "up"])),
        Ok(vec!["up", "right"])
    );
    assert_eq!(parse_directions(&dirs(&[])), Ok(vec![]));
}

#[test]
fn directions_reject_unknown_duplicate_and_opposite() {
    assert!(parse_directions(&dirs(&["fire"])).is_err());
    assert!(parse_directions(&dirs(&["north"])).is_err());
    assert!(parse_directions(&dirs(&["up", "UP"])).is_err());
    assert!(parse_directions(&dirs(&["up", "down"])).is_err());
    assert!(parse_directions(&dirs(&["left", "right"])).is_err());
}

#[test]
fn plan_set_with_fire() {
    let p = plan(&["left"], true, None, Some(10)).unwrap();
    assert_eq!(
        p,
        JoyPlan {
            port: 1,
            action: JoyAction::Set,
            held: vec!["left", "fire"],
            frames: Some(10)
        }
    );
}

#[test]
fn plan_rejects_bad_combinations() {
    assert!(
        plan(&[], false, None, None).is_err(),
        "set with nothing held"
    );
    assert!(plan(&["up"], false, Some("release"), None).is_err());
    assert!(plan(&[], true, Some("release"), None).is_err());
    assert!(plan(&[], false, Some("release"), Some(5)).is_err());
    assert!(plan(&["up"], false, None, Some(0)).is_err());
    assert!(plan(&["up"], false, None, Some(FRAMES_MAX + 1)).is_err());
    assert!(build_plan(Some(3), &dirs(&["up"]), false, None, None).is_err());
}

#[test]
fn plan_release_is_valid_alone() {
    let p = plan(&[], false, Some("release"), None).unwrap();
    assert_eq!(p.action, JoyAction::Release);
    assert!(p.held.is_empty());
}

#[test]
fn config_text_binds_port_one_letters() {
    assert_eq!(
        config_text(1),
        "[Joystick1]\nkUp = i\nkDown = k\nkLeft = j\nkRight = l\nkFire = u\n"
    );
    assert!(config_text(0).starts_with("[Joystick0]\nkUp = t\n"));
}

#[test]
fn option_line_verbatim_and_path_checks() {
    assert_eq!(
        option_line(1, "/tmp/w/joystick1.cfg"),
        Ok("hatari-option --joy1 keys --configfile /tmp/w/joystick1.cfg".to_string())
    );
    assert!(option_line(1, "/tmp/my dir/j.cfg").is_err());
    assert!(option_line(1, "/tmp/a\\b.cfg").is_err());
    assert!(option_line(1, &"/x".repeat(CONFIG_PATH_MAX)).is_err());
}

#[test]
fn set_lines_release_others_then_press_held() {
    assert_eq!(
        set_lines(1, &["up", "fire"]),
        vec![
            "hatari-event keyup k",
            "hatari-event keyup j",
            "hatari-event keyup l",
            "hatari-event keydown i",
            "hatari-event keydown u",
        ]
    );
}

#[test]
fn release_lines_cover_all_port_zero_keys() {
    assert_eq!(
        release_lines(0),
        vec![
            "hatari-event keyup t",
            "hatari-event keyup g",
            "hatari-event keyup f",
            "hatari-event keyup h",
            "hatari-event keyup r",
        ]
    );
}

#[test]
fn bindings_are_distinct_lowercase_letters() {
    let all: Vec<char> = BINDINGS.iter().flatten().copied().collect();
    assert!(all.iter().all(|c| c.is_ascii_lowercase()));
    let mut uniq = all.clone();
    uniq.sort_unstable();
    uniq.dedup();
    assert_eq!(uniq.len(), all.len());
}

#[test]
fn worst_case_queued_release_plus_set_batch_fits_one_fifo_read() {
    let path = format!("/{}", "p".repeat(CONFIG_PATH_MAX - 1));
    let release: usize = release_lines(1).iter().map(|l| l.len() + 1).sum();
    let mut batch = release + option_line(1, &path).unwrap().len() + 1;
    batch += set_lines(1, &["up", "left", "fire"])
        .iter()
        .map(|l| l.len() + 1)
        .sum::<usize>();
    assert!(batch + SENTINEL_HEADROOM <= FIFO_READ_CAP);
}

#[test]
fn finds_event_and_option_errors() {
    assert!(find_hatari_error("ok\nERROR: unrecognized event: 'x'").is_some());
    assert!(
        find_hatari_error("Error while parsing argument \"x\" for option \"--joy<port>\":")
            .is_some()
    );
    assert!(find_hatari_error("Command line with '4' arguments:\n- '--joy1'").is_none());
}
