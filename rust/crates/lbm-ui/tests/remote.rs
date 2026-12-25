use egui::vec2;
use egui_kittest::{
    kittest::{NodeT, Queryable},
    Harness,
};
use lbm_ipc::remote::{Action, Brand, Command, Config, Device, State};
use lbm_ui::remote::{Did, Panel};
struct TestState {
    panel: Panel,
    state: State,
    busy: bool,
    commands: Vec<Command>,
}
fn harness(brand: Brand, paired: bool, width: f32) -> Harness<'static, TestState> {
    let config = Config {
        ip_address: "192.168.1.20".into(),
        mac_address: "AA:BB:CC:DD:EE:FF".into(),
        name: brand.label().into(),
        paired,
        ..Default::default()
    };
    let mut state = State::default();
    match brand {
        Brand::Samsung => state.samsung = config,
        Brand::Hisense => state.hisense = config,
    };
    let mut panel = Panel::default();
    panel.brand = brand;
    panel.load(&state);
    Harness::builder()
        .with_size(vec2(width, 1000.))
        .build_ui_state(
            |ui, s| {
                lbm_ui::theme::install(ui.ctx());
                if let Some(action) = s.panel.show(ui, Some(&s.state), s.busy, None) {
                    match action {
                        Did::Command(c) => s.commands.push(c),
                        Did::Brand(b) => {
                            s.panel.set_brand(b);
                            s.panel.load(&s.state);
                        }
                    }
                }
            },
            TestState {
                panel,
                state,
                busy: false,
                commands: vec![],
            },
        )
}
#[test]
fn navigation_targets_the_selected_brand_without_any_ddc_state() {
    let mut h = harness(Brand::Samsung, true, 300.);
    h.run();
    h.get_by_label("Up").click();
    h.run();
    assert_eq!(
        h.state().commands.last(),
        Some(&Command {
            brand: Brand::Samsung,
            action: Action::Key {
                key: "KEY_UP".into()
            }
        })
    );
    h.get_by_label("Vol +").click();
    h.run();
    assert!(
        matches!(h.state().commands.last(),Some(Command{action:Action::Key{key},..}) if key=="KEY_VOLUP")
    );
}
#[test]
fn unpaired_hisense_offers_pin_setup_and_disables_navigation() {
    let mut h = harness(Brand::Hisense, false, 300.);
    h.run();
    assert!(h.get_by_label("OK").accesskit_node().is_disabled());
    h.get_by_label("Request VIDAA PIN").click();
    h.run();
    assert_eq!(
        h.state().commands.last(),
        Some(&Command {
            brand: Brand::Hisense,
            action: Action::RequestPin {
                ip_address: "192.168.1.20".into()
            }
        })
    );
}
#[test]
fn a_vidaa_pin_waits_until_the_selected_display_is_saved() {
    let mut h = harness(Brand::Hisense, false, 300.);
    h.state_mut().state.devices = vec![Device {
        ip_address: "192.168.1.30".into(),
        name: "Other TV".into(),
        ..Default::default()
    }];
    h.run();
    assert!(!h
        .get_by_label("Request VIDAA PIN")
        .accesskit_node()
        .is_disabled());
    h.get_by_label("Other TV · 192.168.1.30").click();
    h.run();
    assert!(h
        .get_by_label("Request VIDAA PIN")
        .accesskit_node()
        .is_disabled());
    h.get_by_label("Save address").click();
    h.run();
    assert!(matches!(
        &h.state().commands.last().unwrap().action,
        Action::Save { ip_address, .. } if ip_address == "192.168.1.30"
    ));
    h.state_mut().state.hisense.ip_address = "192.168.1.30".into();
    h.run();
    assert!(!h
        .get_by_label("Request VIDAA PIN")
        .accesskit_node()
        .is_disabled());
}
#[test]
fn the_controller_mac_can_be_given_when_it_cannot_be_detected() {
    let mut h = harness(Brand::Hisense, false, 300.);
    h.run();
    let field = "Controller MAC · this computer";
    let is_input =
        |n: &egui_kittest::Node<'_>| n.accesskit_node().role() == egui::accesskit::Role::TextInput;
    h.get_all_by_label(field).find(is_input).unwrap().focus();
    h.run();
    h.get_all_by_label(field)
        .find(is_input)
        .unwrap()
        .type_text("11:22:33:44:55:66");
    h.run();
    h.get_by_label("Save address").click();
    h.run();
    assert!(matches!(
        &h.state().commands.last().unwrap().action,
        Action::Save { controller_mac, .. } if controller_mac == "11:22:33:44:55:66"
    ));
}
#[test]
#[cfg(not(windows))]
fn samsung_remote_snapshot() {
    let mut h = harness(Brand::Samsung, true, 280.);
    h.run();
    h.snapshot("remote-samsung");
}
#[test]
#[cfg(not(windows))]
fn hisense_setup_snapshot() {
    let mut h = harness(Brand::Hisense, false, 280.);
    h.run();
    h.snapshot("remote-hisense-setup");
}
#[test]
fn a_recorded_key_counts_repeats_and_keeps_only_the_pauses_that_wait_for_the_screen() {
    use lbm_ui::remote::recorded;
    let s = recorded("", "KEY_SOURCE", None);
    let s = recorded(&s, "KEY_LEFT", Some(1530));
    assert_eq!(s, "KEY_SOURCE,1500,KEY_LEFT");
    let s = recorded(&s, "KEY_LEFT", Some(200));
    let s = recorded(&s, "KEY_LEFT", Some(250));
    assert_eq!(s, "KEY_SOURCE,1500,KEY_LEFT*3");
    // A long pause is cut to 3 s and ends the count.
    let s = recorded(&s, "KEY_LEFT", Some(12_000));
    assert_eq!(s, "KEY_SOURCE,1500,KEY_LEFT*3,3000,KEY_LEFT");
    let s = recorded(&s, "KEY_ENTER", Some(100));
    assert_eq!(s, "KEY_SOURCE,1500,KEY_LEFT*3,3000,KEY_LEFT,KEY_ENTER");
    // Typed by hand: a written count goes on, a written wait is kept.
    assert_eq!(recorded("KEY_UP * 4", "KEY_UP", None), "KEY_UP*5");
    assert_eq!(
        recorded("KEY_UP,700", "KEY_UP", Some(900)),
        "KEY_UP,700,KEY_UP"
    );
}
fn with_macros(h: &mut Harness<'static, TestState>, macros: Vec<lbm_ipc::remote::Macro>) {
    h.state_mut().state.samsung.macros = macros;
}
#[test]
fn a_macro_is_recorded_from_the_remote_saved_and_played_by_name() {
    let mut h = harness(Brand::Samsung, true, 400.);
    h.run();
    h.get_by_label("Macros and picture settings").click();
    h.run();
    h.get_by_label("New macro").click();
    h.run();
    h.get_by_label("Record keys").click();
    h.run();
    for _ in 0..3 {
        h.get_by_label("Left").click();
        h.run();
    }
    h.get_by_label("OK").click();
    h.run();
    // The keys went to the screen while they were recorded.
    let keys: Vec<&str> = h
        .state()
        .commands
        .iter()
        .filter_map(|c| match &c.action {
            Action::Key { key } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(keys, ["KEY_LEFT", "KEY_LEFT", "KEY_LEFT", "KEY_ENTER"]);
    h.get_by_label("Save macro").click();
    h.run();
    let Some(Command {
        action: Action::SaveMacro { id, name, sequence },
        ..
    }) = h.state().commands.last().cloned()
    else {
        panic!("{:?}", h.state().commands.last());
    };
    assert_eq!((id.as_str(), name.as_str()), ("", "Macro 1"));
    assert!(sequence.starts_with("KEY_LEFT"), "{sequence}");
    assert!(sequence.ends_with("KEY_ENTER"), "{sequence}");
    // The editor stays until the agent lists the macro.
    assert!(h.query_by_label("Cancel").is_some());
    let saved = lbm_ipc::remote::Macro {
        id: "1".into(),
        name,
        sequence,
    };
    with_macros(&mut h, vec![saved]);
    let state = h.state().state.clone();
    h.state_mut().panel.observed(&state);
    h.run();
    assert!(h.query_by_label("Cancel").is_none());
    h.get_by_label("Play Macro 1").click();
    h.run();
    assert_eq!(
        h.state().commands.last().map(|c| &c.action),
        Some(&Action::RunMacro { id: "1".into() })
    );
    h.get_by_label("Delete Macro 1").click();
    h.run();
    assert_eq!(
        h.state().commands.last().map(|c| &c.action),
        Some(&Action::DeleteMacro { id: "1".into() })
    );
}
fn saved_name(h: &mut Harness<'static, TestState>) -> String {
    h.get_by_label("Record keys").click();
    h.run();
    h.get_by_label("Left").click();
    h.run();
    h.get_by_label("Save macro").click();
    h.run();
    match h.state().commands.last().map(|c| &c.action) {
        Some(Action::SaveMacro { name, .. }) => name.clone(),
        other => panic!("{other:?}"),
    }
}
#[test]
fn a_new_macro_is_offered_a_name_no_other_has() {
    let mut h = harness(Brand::Samsung, true, 400.);
    // Macro 1 deleted, Macro 2 left: the count alone would offer Macro 2 again.
    with_macros(
        &mut h,
        vec![lbm_ipc::remote::Macro {
            id: "2".into(),
            name: "Macro 2".into(),
            sequence: "KEY_SOURCE".into(),
        }],
    );
    h.run();
    h.get_by_label("Macros and picture settings").click();
    h.run();
    h.get_by_label("New macro").click();
    h.run();
    assert_eq!(saved_name(&mut h), "Macro 3");
}
#[test]
fn a_macro_being_written_stays_with_its_brand() {
    let mut h = harness(Brand::Samsung, true, 400.);
    h.state_mut().state.hisense = Config {
        ip_address: "192.168.1.21".into(),
        paired: true,
        ..Default::default()
    };
    h.run();
    h.get_by_label("Macros and picture settings").click();
    h.run();
    h.get_by_label("New macro").click();
    h.run();
    h.get_by_label("Record keys").click();
    h.run();
    assert!(h.query_by_label("Cancel").is_some());
    h.get_by_label(Brand::Hisense.label()).click();
    h.run();
    // The Samsung draft is not offered for saving on the Hisense remote.
    assert!(h.query_by_label("Save macro").is_none());
    assert!(h.query_by_label("Cancel").is_none());
}
