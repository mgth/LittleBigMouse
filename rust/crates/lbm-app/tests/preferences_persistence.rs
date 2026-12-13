//! App preferences must survive stale layout windows and unrelated setting edits.
use lbm_agent::{
    api::Request,
    discovery::Discovery,
    reconcile::World,
    world::{AgentWorld, SystemWorld},
};
use lbm_layout::model::{Layout, LayoutOptions};
use lbm_store::{JsonLayoutStore, LayoutPersistence, LayoutStore, PersistencePlatform};
use serde_json::{json, Value};

struct Platform;
impl PersistencePlatform for Platform {
    fn is_elevated(&self) -> bool {
        false
    }
}
fn world(dir: &std::path::Path) -> SystemWorld<JsonLayoutStore, Platform> {
    let excluded = dir.join("Excluded.txt");
    let mut world = SystemWorld::new(
        Discovery::Fallback,
        LayoutPersistence::with_excluded_list_file(
            JsonLayoutStore::new(dir.to_owned()),
            Platform,
            move || excluded.clone(),
        ),
    );
    world.rebuild_layout();
    world
}
fn request((method, extra): (&str, Value)) -> Request {
    let mut frame = json!({"Id":1,"Method":method});
    frame
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value::<lbm_agent::api::RequestFrame>(frame)
        .unwrap()
        .request
}
fn save_options(world: &mut impl AgentWorld, before: &LayoutOptions, after: &LayoutOptions) {
    let Request::SaveOptions {
        options,
        excluded,
        load_at_startup,
    } = request(lbm_app::settings::save_options(before, after, None))
    else {
        unreachable!()
    };
    world
        .save_options(options.as_deref(), excluded.as_deref(), load_at_startup)
        .unwrap();
}
fn enabled(dir: &std::path::Path, id: &str) -> bool {
    JsonLayoutStore::new(dir.to_owned())
        .read(id, &[])
        .unwrap()
        .global_options
        .unwrap()
        .vcp_control
        .unwrap()
}

#[test]
fn display_lab_survives_stale_layout_saves_unrelated_settings_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = world(dir.path());
    let mut stale = Layout::new(LayoutOptions::default());
    lbm_layout::linux::populate(&mut stale, &[], |_| Ok::<(), std::io::Error>(())).unwrap();
    assert!(!stale.options.vcp_control);
    let defaults = LayoutOptions::default();
    let mut current = defaults.clone();
    current.vcp_control = true;
    save_options(&mut agent, &defaults, &current);
    assert!(enabled(dir.path(), &stale.id));

    // Another window had Display Lab disabled when it opened, then moved a monitor.
    let monitor = stale.monitors()[0].id.clone();
    stale.set_location(&monitor, lbm_layout::geo::Point::new(123., 45.));
    let Request::SaveLayout {
        layout_id,
        document,
    } = request(lbm_app::settings::save_layout(&stale))
    else {
        unreachable!()
    };
    agent.edit(&layout_id, &document).unwrap();
    agent.save_layout().unwrap();
    assert!(
        enabled(dir.path(), &stale.id),
        "a layout save overwrote Display Lab"
    );

    // The same stale window changes a different preference.
    let mut unrelated = defaults.clone();
    unrelated.debug_tools = true;
    save_options(&mut agent, &defaults, &unrelated);
    assert!(
        enabled(dir.path(), &stale.id),
        "an unrelated preference overwrote Display Lab"
    );
    drop(agent);
    let mut restarted = world(dir.path());
    restarted.save_layout().unwrap();
    assert!(
        enabled(dir.path(), &stale.id),
        "Display Lab was lost on restart"
    );

    // Intentional disabling must still persist, rather than being forced on.
    current.debug_tools = true;
    let mut disabled = current.clone();
    disabled.vcp_control = false;
    save_options(&mut restarted, &current, &disabled);
    drop(restarted);
    world(dir.path()).save_layout().unwrap();
    assert!(!enabled(dir.path(), &stale.id));
}

#[test]
fn preferences_are_autosaved_and_do_not_turn_layout_save_or_undo_on() {
    let mut layout = Layout::new(LayoutOptions::default());
    let saved = lbm_app::saved::Reference::of(&layout);
    layout.edit_options(|o| o.vcp_control = true);
    assert!(saved.holds(&layout));
    layout.edit_options(|o| o.loop_x = true);
    assert!(
        !saved.holds(&layout),
        "layout options still belong to Save and Undo"
    );
}

#[test]
fn unanswered_preferences_accumulate_and_only_the_latest_answer_clears_them() {
    use lbm_app::settings::{save_options, PendingOptions};
    let base = LayoutOptions::default();
    let mut minimized = base.clone();
    minimized.start_minimized = !base.start_minimized;
    let mut both = minimized.clone();
    both.load_at_startup = !base.load_at_startup;

    let mut pending = PendingOptions::default();
    assert!(pending.is_empty());
    pending.add(save_options(&base, &minimized, None).1, Some("/a"), &base);
    pending.add(
        save_options(&minimized, &both, Some(&["game.exe".to_owned()])).1,
        Some("/a"),
        &minimized,
    );
    let (method, request) = pending.request().unwrap();
    assert_eq!(method, "SaveOptions");
    assert_eq!(
        request["Options"].as_object().unwrap().len(),
        1,
        "only what changed may be replayed: {request}"
    );
    assert_eq!(request["Options"]["StartMinimized"], !base.start_minimized);
    assert_eq!(request["LoadAtStartup"], !base.load_at_startup);
    assert_eq!(pending.excluded().unwrap(), ["game.exe"]);

    // Options read again from the store get the unanswered changes back.
    let mut reloaded = base.clone();
    pending.apply(&mut reloaded);
    assert_eq!(reloaded.start_minimized, both.start_minimized);
    assert_eq!(reloaded.load_at_startup, both.load_at_startup);

    pending.sent(7);
    assert!(pending.answered(6, true).is_none());
    assert!(!pending.is_empty(), "an older answer says nothing");
    pending.disconnected();
    assert!(pending.answered(7, true).is_none());
    assert!(!pending.is_empty(), "that connection's ids are gone");
    assert!(
        pending.connected_to(Some("/a")).is_none(),
        "the same configuration"
    );
    pending.sent(3);
    assert!(
        pending.answered(3, false).is_none(),
        "taken: nothing to put back"
    );
    assert!(pending.is_empty());

    // Refused: what the controls showed before the first change comes back, and only
    // what the changes changed (#849 review).
    pending.add(save_options(&base, &both, None).1, Some("/a"), &base);
    pending.sent(4);
    let refused = pending.answered(4, true).expect("refused, given back");
    assert!(pending.is_empty());
    let mut shown = both.clone();
    shown.loop_x = !base.loop_x;
    shown.vcp_control = !base.vcp_control;
    refused.revert(&mut shown);
    assert_eq!(shown.start_minimized, base.start_minimized);
    assert_eq!(shown.load_at_startup, base.load_at_startup);
    assert_eq!(shown.loop_x, !base.loop_x, "a layout edit stays");
    assert_eq!(
        shown.vcp_control, !base.vcp_control,
        "a preference the refused changes did not touch stays"
    );
    assert!(!refused.excluded_changed());

    // Refused for the autostart alone, the rest stored by the agent: only the autostart
    // choice is taken back (#849 review).
    pending.add(
        save_options(&base, &both, Some(&["b.exe".to_owned()])).1,
        Some("/a"),
        &base,
    );
    pending.sent(5);
    let why = format!(
        "{}the entry could not be written",
        lbm_ipc::options::AUTOSTART_NOT_SAVED
    );
    let refused = pending.answered(5, true).unwrap().refused_by(&why);
    let mut shown = both.clone();
    refused.revert(&mut shown);
    assert_eq!(shown.load_at_startup, base.load_at_startup, "taken back");
    assert_eq!(shown.start_minimized, both.start_minimized, "stored: kept");
    assert!(!refused.excluded_changed(), "stored: not read again");
    // Any other refusal takes back everything, as from an older agent.
    pending.add(save_options(&base, &both, None).1, Some("/a"), &base);
    pending.sent(6);
    let refused = pending.answered(6, true).unwrap().refused_by("disk full");
    let mut shown = both.clone();
    refused.revert(&mut shown);
    assert_eq!(shown.start_minimized, base.start_minimized);

    // Changes made over one agent configuration are not written into another's: the
    // excluded list of one data directory replayed into another (#849 review).
    pending.add(
        save_options(&base, &minimized, Some(&["a.exe".to_owned()])).1,
        Some("/a"),
        &base,
    );
    let dropped = pending
        .connected_to(Some("/b"))
        .expect("dropped, given back");
    assert!(pending.is_empty());
    let mut shown = minimized.clone();
    dropped.revert(&mut shown);
    assert_eq!(shown.start_minimized, base.start_minimized);
    assert!(dropped.excluded_changed());
}
