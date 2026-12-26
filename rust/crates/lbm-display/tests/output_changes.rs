//! Real command generation/validation with a compositor double, never the test desktop.
use lbm_display::linux::drm::EdidMap;
use lbm_display::linux::{
    inventory_signature, kscreen,
    topology::{change_checked_with, change_remembered, Asked, Change, Places},
    xrandr, Backend,
};
use lbm_layout::linux::LinuxMonitor;
use std::cell::Cell;

fn output(name: &str, enabled: bool, primary: bool) -> LinuxMonitor {
    LinuxMonitor {
        connector_name: name.into(),
        enabled,
        primary,
        ..LinuxMonitor::fallback()
    }
}

#[test]
fn connected_but_disabled_xrandr_outputs_can_be_found_again() {
    let text = "DP-1 connected primary 1920x1080+0+0\nHDMI-1 connected (normal left inverted right x axis y axis)\nDP-2 disconnected (normal)\nBAD connected 99999999999999x1+0+0";
    let live = xrandr::parse_connected(text, &Default::default());
    assert_eq!(live.len(), 2);
    assert!(live[0].enabled);
    assert_eq!(live[1].connector_name, "HDMI-1");
    assert!(!live[1].enabled);
    assert!(!live[1].primary);
    assert_eq!(
        xrandr::parse(text, &Default::default()).len(),
        1,
        "layout discovery is unchanged"
    );
}

#[test]
fn outputs_left_or_above_the_origin_remain_enabled_in_the_inventory() {
    let live = xrandr::parse_connected(
        "DP-1 connected 1920x1080-1920-1080\nDP-2 connected primary 1920x1080+0+0",
        &Default::default(),
    );
    assert_eq!(live.len(), 2);
    assert!(live.iter().all(|m| m.enabled));
    assert_eq!((live[0].logical_x, live[0].logical_y), (-1920.0, -1080.0));
}

#[test]
fn stale_missing_ambiguous_and_last_screen_actions_never_run_a_command() {
    let one = vec![output("DP-1", true, true)];
    for (before, target, action, signature) in [
        (
            one.clone(),
            "DP-1",
            Change::Detach,
            inventory_signature(Backend::XRandR, &one, &EdidMap::default()),
        ),
        (
            one.clone(),
            "missing",
            Change::Attach,
            inventory_signature(Backend::XRandR, &one, &EdidMap::default()),
        ),
        (one.clone(), "DP-1", Change::Primary, "stale".into()),
        (
            {
                let mut v = one.clone();
                v.push(output("HDMI-1", false, false));
                v
            },
            "HDMI-1",
            Change::Primary,
            String::new(),
        ),
        (
            vec![one[0].clone(), one[0].clone()],
            "DP-1",
            Change::Detach,
            String::new(),
        ),
    ] {
        let signature = if signature.is_empty() {
            inventory_signature(Backend::XRandR, &before, &EdidMap::default())
        } else {
            signature
        };
        let result = change_checked_with(
            Backend::XRandR,
            action,
            target,
            &signature,
            &EdidMap::default(),
            || Ok(before.clone()),
            |_, _| panic!("must refuse before invoking the compositor"),
        );
        assert!(result.is_err());
    }
}

#[test]
fn each_change_is_checked_against_the_state_reported_after_the_command() {
    for backend in [Backend::KScreen, Backend::XRandR] {
        for action in [Change::Primary, Change::Attach, Change::Detach] {
            let before = vec![
                output("DP-1", true, true),
                output("HDMI-1", action != Change::Attach, false),
            ];
            let mut after = before.clone();
            match action {
                Change::Primary => {
                    after[0].primary = false;
                    after[1].primary = true;
                }
                Change::Attach => after[1].enabled = true,
                Change::Detach => after[1].enabled = false,
            }
            let sent = Cell::new(false);
            let actual = change_checked_with(
                backend,
                action,
                "HDMI-1",
                &inventory_signature(backend, &before, &EdidMap::default()),
                &EdidMap::default(),
                || {
                    Ok(if sent.get() {
                        after.clone()
                    } else {
                        before.clone()
                    })
                },
                |program, args| {
                    let (expected, mut arguments) =
                        lbm_display::linux::topology::command(backend, action, "HDMI-1");
                    if (backend, action) == (Backend::XRandR, Change::Attach) {
                        arguments.extend(["--right-of", "DP-1"].map(str::to_owned));
                    }
                    assert_eq!(program, expected);
                    assert_eq!(args, arguments);
                    sent.set(true);
                    Ok(())
                },
            )
            .unwrap();
            assert!(sent.get());
            assert_eq!(actual, after);
        }
    }
}

#[test]
fn a_successful_exit_without_a_changed_state_is_not_success() {
    let before = vec![output("DP-1", true, true), output("HDMI-1", true, false)];
    let result = change_checked_with(
        Backend::XRandR,
        Change::Detach,
        "HDMI-1",
        &inventory_signature(Backend::XRandR, &before, &EdidMap::default()),
        &EdidMap::default(),
        || Ok(before.clone()),
        |_, _| Ok(()),
    );
    assert!(result.unwrap_err().contains("did not confirm"));
    let failed = change_checked_with(
        Backend::XRandR,
        Change::Detach,
        "HDMI-1",
        &inventory_signature(Backend::XRandR, &before, &EdidMap::default()),
        &EdidMap::default(),
        || Ok(before.clone()),
        |_, _| Err("compositor refused".into()),
    );
    assert_eq!(failed.unwrap_err(), "compositor refused");
}

#[test]
fn a_detached_output_that_keeps_the_primary_marker_stays_in_the_inventory() {
    // xrandr prints `primary` whether or not the output has a mode.
    let text = "DP-1 connected primary (normal left inverted right x axis y axis)\nHDMI-1 connected 1920x1080+0+0";
    let live = xrandr::parse_connected(text, &Default::default());
    assert_eq!(live.len(), 2);
    let dp1 = live.iter().find(|m| m.connector_name == "DP-1").unwrap();
    assert!(!dp1.enabled);
    assert!(dp1.primary, "the system's primary flag is kept");
    assert!(
        !live
            .iter()
            .find(|m| m.connector_name == "HDMI-1")
            .unwrap()
            .primary
    );

    // Detaching the primary is confirmed by that inventory, not taken for a failure.
    let before = xrandr::parse_connected(
        "DP-1 connected primary 1920x1080+0+0\nHDMI-1 connected 1920x1080+1920+0",
        &Default::default(),
    );
    let sent = Cell::new(false);
    let after = change_checked_with(
        Backend::XRandR,
        Change::Detach,
        "DP-1",
        &inventory_signature(Backend::XRandR, &before, &EdidMap::default()),
        &EdidMap::default(),
        || {
            Ok(if sent.get() {
                live.clone()
            } else {
                before.clone()
            })
        },
        |_, _| {
            sent.set(true);
            Ok(())
        },
    )
    .unwrap();
    assert!(sent.get());
    assert_eq!(after, live);
}

#[test]
fn the_layouts_anchoring_primary_is_not_the_systems_primary() {
    // No `primary` at all: layout discovery anchors one, the actions inventory does not.
    let text = "DP-1 connected 1920x1080+0+0\nHDMI-1 connected 1920x1080+1920+0";
    assert!(xrandr::parse(text, &Default::default())[0].primary);
    let live = xrandr::parse_connected(text, &Default::default());
    assert!(live.iter().all(|m| !m.primary));

    let json = r#"{"outputs": [
        {"connected": true, "enabled": true, "name": "DP-1", "pos": {"x": 0, "y": 0}},
        {"connected": true, "enabled": true, "name": "HDMI-1", "pos": {"x": 1920, "y": 0}}]}"#;
    assert!(kscreen::parse(json, &Default::default()).unwrap()[0].primary);
    let reported = kscreen::parse_reported(json, &Default::default()).unwrap();
    assert!(reported.iter().all(|m| !m.primary));

    // So Make primary on that output really asks the compositor.
    for (backend, before) in [(Backend::XRandR, live), (Backend::KScreen, reported)] {
        let mut after = before.clone();
        after[0].primary = true;
        let calls = Cell::new(0);
        let result = change_checked_with(
            backend,
            Change::Primary,
            "DP-1",
            &inventory_signature(backend, &before, &EdidMap::default()),
            &EdidMap::default(),
            || {
                Ok(if calls.get() > 0 {
                    after.clone()
                } else {
                    before.clone()
                })
            },
            |_, _| {
                calls.set(calls.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 1, "{backend:?}");
        assert_eq!(result, after);
    }
}

/// A monitor action goes through the session's own backend: xrandr answering for a
/// KScreen session that did not answer is a wait, not a backend to act through (#849
/// review: a detach went through xrandr while KScreen was back).
#[test]
fn a_kscreen_session_acts_through_kscreen_only() {
    use lbm_display::linux::topology::action_backend;
    use Backend::{KScreen, XRandR};
    assert!(action_backend(Some(XRandR), Some(KScreen)).is_err());
    assert_eq!(action_backend(Some(KScreen), Some(KScreen)), Ok(KScreen));
    assert_eq!(action_backend(Some(XRandR), Some(XRandR)), Ok(XRandR));
    assert_eq!(action_backend(Some(XRandR), None), Ok(XRandR));
    assert!(action_backend(None, Some(KScreen)).is_err());
}

/// DP-1's in [`turned_left`].
const MODE: Option<(&str, &str)> = Some(("2560x1440", "60.00"));

/// xrandr's desktop: DP-1, the left screen, turned, HDMI-1 and, when `more`, DP-2.
fn turned_left(more: bool) -> Vec<LinuxMonitor> {
    let mut text = "DP-1 connected 1440x2560+0+0 left (normal left inverted right x axis y axis)\n\
         HDMI-1 connected primary 1920x1080+1440+500 (normal left inverted right x axis y axis)"
        .to_owned();
    if more {
        text.push_str("\nDP-2 connected 1920x1080+3360+0");
    }
    xrandr::parse_connected(&text, &Default::default())
}

/// Detaches DP-1 from `before`, then attaches it to `now`: the arguments of each command.
/// The first `refused` attaches are refused.
fn there_and_back(
    before: &[LinuxMonitor],
    now: &[LinuxMonitor],
    mode: Option<(&str, &str)>,
    refused: usize,
) -> Vec<String> {
    let off = |live: &[LinuxMonitor]| {
        let mut live = live.to_vec();
        live[0].enabled = false;
        live
    };
    let mut places = Places::new();
    let mut sent = Vec::new();
    for (action, from, to) in [
        (Change::Detach, before.to_vec(), off(before)),
        (Change::Attach, off(now), now.to_vec()),
    ] {
        let signature = inventory_signature(Backend::XRandR, &from, &EdidMap::default());
        let asked = Asked {
            backend: Backend::XRandR,
            action,
            connector: "DP-1",
            signature: &signature,
        };
        let mode = mode.map(|(m, r)| (m.to_owned(), r.to_owned()));
        let states = Cell::new(Some(from));
        let mut left = refused;
        change_remembered(
            asked,
            &EdidMap::default(),
            &mut places,
            mode.filter(|_| action == Change::Detach),
            || Ok(states.take().unwrap_or_else(|| to.clone())),
            |_, args| {
                sent.push(args.join(" "));
                if action == Change::Attach && left > 0 {
                    left -= 1;
                    return Err("cannot find mode".into());
                }
                Ok(())
            },
        )
        .unwrap();
    }
    assert_eq!(sent.remove(0), "--output DP-1 --off");
    sent
}

/// X forgets the place of an output switched off, and moves the others when it was the
/// leftmost: all are put back as they were.
#[test]
fn an_output_detached_through_xrandr_goes_back_where_it_was() {
    let mode = Some(("2560x1440", "143.97"));
    let back = "--output HDMI-1 --pos 1440x500 --output DP-1 --mode 2560x1440 --rate 143.97 \
                --rotate left --pos 0x0";
    let before = turned_left(false);
    let mut now = before.clone();
    (now[1].logical_x, now[1].logical_y) = (0.0, 0.0);
    assert_eq!(there_and_back(&before, &now, mode, 0), [back]);
    // The others did not move.
    assert_eq!(there_and_back(&before, &before, mode, 0), [back]);
    // A mode of the user's own, as cvt names it, or an interlaced one.
    for name in ["2560x1440_60.00", "2560x1440i"] {
        let commands = there_and_back(&before, &now, Some((name, "60.00")), 0);
        assert!(commands[0].ends_with("--pos 0x0"), "{commands:?}");
    }
    // Refused, its mode gone: beside the others.
    let beside = "--output DP-1 --auto --right-of HDMI-1";
    assert_eq!(there_and_back(&before, &now, mode, 1), [back, beside]);
    // Its mode not read, or not the size it had (scaled): it might not fit there.
    for mode in [None, Some(("3840x2160", "60.00")), Some(("odd", "60.00"))] {
        assert_eq!(there_and_back(&before, &now, mode, 0), [beside]);
    }
}

/// Two detached, then attached in the same order: each back where it was, though the
/// second left a desktop the first was not on.
#[test]
fn outputs_detached_in_turn_go_back_in_any_order() {
    let all = turned_left(true);
    let only = |on: &[usize], dx: f64| {
        let mut live = all.clone();
        for (i, m) in live.iter_mut().enumerate() {
            m.enabled = on.contains(&i);
            m.logical_x += dx;
        }
        live
    };
    for order in [[0, 2], [2, 0]] {
        let mut places = Places::new();
        let mut last = String::new();
        // DP-1 is the leftmost: the others move once it goes.
        let one_gone = only(
            if order[0] == 0 { &[1, 2] } else { &[0, 1] },
            if order[0] == 0 { -1440.0 } else { 0.0 },
        );
        let both_gone = only(&[1], -1440.0);
        let one_back = only(if order[0] == 0 { &[0, 1] } else { &[1, 2] }, 0.0);
        for (which, action, from, to) in [
            (order[0], Change::Detach, all.clone(), one_gone.clone()),
            (order[1], Change::Detach, one_gone, both_gone.clone()),
            (order[0], Change::Attach, both_gone, one_back.clone()),
            (order[1], Change::Attach, one_back, all.clone()),
        ] {
            let signature = inventory_signature(Backend::XRandR, &from, &EdidMap::default());
            let asked = Asked {
                backend: Backend::XRandR,
                action,
                connector: &all[which].connector_name,
                signature: &signature,
            };
            let mode = ["2560x1440", "", "1920x1080"][which].to_owned();
            let states = Cell::new(Some(from));
            change_remembered(
                asked,
                &EdidMap::default(),
                &mut places,
                Some((mode, "60.00".to_owned())),
                || Ok(states.take().unwrap_or_else(|| to.clone())),
                |_, args| {
                    last = args.join(" ");
                    Ok(())
                },
            )
            .unwrap();
        }
        let name = &all[order[1]].connector_name;
        let (x, y) = (all[order[1]].logical_x, all[order[1]].logical_y);
        assert!(last.ends_with(&format!("--pos {x}x{y}")), "{name}: {last}");
    }
}

/// The others arranged otherwise since, resized, or one more: its old place may be over one.
#[test]
fn an_output_whose_place_is_taken_goes_beside_the_others() {
    let before = turned_left(true);
    let beside = ["--output DP-1 --auto --right-of DP-2"];
    let mut moved = before.clone();
    moved[2].logical_y += 100.0;
    assert_eq!(there_and_back(&before, &moved, MODE, 0), beside);
    let mut resized = before.clone();
    resized[2].logical_width = 2560.0;
    assert_eq!(there_and_back(&before, &resized, MODE, 0), beside);
    assert_eq!(
        there_and_back(&turned_left(false), &before, MODE, 0),
        beside
    );
    // One gone meanwhile takes no place.
    let back = there_and_back(&before, &turned_left(false), MODE, 0);
    assert!(back[0].ends_with("--pos 0x0"), "{back:?}");
    // Back above it, on a desktop that starts lower than it did then.
    let alone = turned_left(false)[1].clone();
    let mut below = [alone.clone(), alone];
    below[0].connector_name = "DP-1".into();
    below[0].logical_y = -580.0;
    let mode = Some(("1920x1080", "60.00"));
    assert_eq!(
        there_and_back(&below, &below, mode, 0),
        [
            "--output HDMI-1 --pos 0x1080 --output DP-1 --mode 1920x1080 --rate 60.00 \
          --rotate normal --pos 0x0"
        ]
    );
}

#[test]
fn the_mode_xrandr_marks_current_is_read_with_its_rate() {
    let text = "Screen 0: minimum 320 x 200\n\
        DP-1 connected 2560x1440+0+0 (normal) 597mm x 336mm\n   \
        3840x2160     60.00 +  30.00\n   2560x1440     59.95   143.97*  120.00\n\
        HDMI-1 connected primary 1920x1080+2560+0\n   1920x1080i    60.00*+  50.00\n\
        DP-2 connected (normal)\n   1024x768      60.00 +\nDP-3 disconnected";
    let mode = |connector| xrandr::current_mode(text, connector);
    let said = |m: &str, r: &str| Some((m.to_owned(), r.to_owned()));
    assert_eq!(mode("DP-1"), said("2560x1440", "143.97"));
    assert_eq!(mode("HDMI-1"), said("1920x1080i", "60.00"));
    for none in ["DP-2", "DP-3", "DP-9"] {
        assert_eq!(mode(none), None);
    }
}
