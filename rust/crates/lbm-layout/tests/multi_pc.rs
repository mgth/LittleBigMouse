//! A remote machine's screens in this machine's layout (docs/multi-pc.md, "Model"):
//! the merge, the shared panel's active source, the profile, local-only helpers, and
//! the zones the engine routes on across machines.

mod common;

use common::design_options;
use lbm_layout::geo::Rect;
use lbm_layout::linux::{add_monitor, LinuxEdid, LinuxMonitor};
use lbm_layout::model::{panel_key, Layout, HOST_GAP_PX};
use lbm_layout::remote::{merge_remote, merge_remotes, remote_source_id, RemoteMonitor};
use lbm_layout::zoning::{compute_zones, ZonesLayout};

const LAPTOP: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const DESKTOP: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn edid(manufacturer: &str, product: &str, serial: &str, w: f64, h: f64) -> LinuxEdid {
    LinuxEdid {
        manufacturer_code: Some(manufacturer.to_owned()),
        product_code: Some(product.to_owned()),
        serial: Some("00000000".to_owned()),
        serial_number: Some(serial.to_owned()),
        model: Some(format!("{manufacturer} {product}")),
        physical_width: w,
        physical_height: h,
        video_interface: Some("DisplayPort".to_owned()),
        rejected_size_mm: None,
    }
}

fn output(connector: &str, x: f64, width: f64, height: f64, edid: LinuxEdid) -> LinuxMonitor {
    LinuxMonitor {
        connector_name: connector.to_owned(),
        logical_x: x,
        logical_y: 0.0,
        logical_width: width,
        logical_height: height,
        pixel_width: width as i32,
        pixel_height: height as i32,
        scale: 1.0,
        width_mm: edid.physical_width,
        height_mm: edid.physical_height,
        primary: x == 0.0,
        enabled: true,
        orientation: 0,
        frequency: 60,
        edid: Some(edid),
    }
}

/// This machine: a Dell at the origin (the panel the laptop shares) and a Samsung to
/// its right.
fn local() -> Layout {
    let mut layout = Layout::new(design_options());
    add_monitor(
        &mut layout,
        &output(
            "DP-1",
            0.0,
            2560.0,
            1440.0,
            edid("DEL", "4065", "ABC123", 597.0, 336.0),
        ),
    );
    add_monitor(
        &mut layout,
        &output(
            "DP-2",
            2560.0,
            1920.0,
            1080.0,
            edid("SAM", "1234", "XYZ", 527.0, 296.0),
        ),
    );
    layout
}

fn remote(id: &str, connector: &str, key: Option<&str>, x: i32, w: i32, h: i32) -> RemoteMonitor {
    RemoteMonitor {
        id: id.to_owned(),
        connector: connector.to_owned(),
        name: connector.to_owned(),
        panel_key: key.map(str::to_owned),
        pnp_code: key.map(|k| k.split('_').next().unwrap().to_owned()),
        x,
        y: 0,
        width: w,
        height: h,
        scale: 1.0,
        attached: true,
        width_mm: 302.0,
        height_mm: 188.0,
        input_source: None,
        ..RemoteMonitor::default()
    }
}

/// The laptop: the Dell on its HDMI port, and its own panel, left of its primary as
/// it sees them (negative desktop coordinates), and primary on its side.
fn laptop() -> Vec<RemoteMonitor> {
    let mut panel = remote("LEN40A0_7", "eDP-1", Some("LEN40A0_7"), -1920, 1920, 1200);
    panel.input_source = None;
    let mut dell = remote(
        "DEL4065_ABC123",
        "HDMI-1",
        Some("DEL4065_ABC123"),
        0,
        1920,
        1080,
    );
    dell.input_source = Some(0x11);
    vec![panel, dell]
}

fn with_laptop() -> Layout {
    let mut layout = local();
    merge_remote(&mut layout, LAPTOP, "laptop", &laptop());
    layout
}

fn shared_id() -> &'static str {
    "DEL4065_ABC123"
}

/// The laptop's own panel: a monitor named by its panel key, shown through a source
/// named after the laptop.
const PANEL: &str = "LEN40A0_7";

fn panel_source() -> String {
    remote_source_id(LAPTOP, "LEN40A0_7")
}

fn zone_summary(zones: &ZonesLayout) -> Vec<(String, Option<String>, Rect)> {
    zones
        .main_zones
        .iter()
        .map(|&i| {
            let z = &zones.zones[i];
            (
                z.device_id.clone().unwrap(),
                z.host.clone(),
                z.pixels_bounds,
            )
        })
        .collect()
}

#[test]
fn the_panel_key_is_make_model_and_serial_string_else_the_binary_serial() {
    assert_eq!(
        panel_key(Some("DEL"), Some("4065"), Some("ABC123"), Some("0000ABCD")).as_deref(),
        Some("DEL4065_ABC123")
    );
    assert_eq!(
        panel_key(Some("DEL"), Some("4065"), Some(""), Some("0000ABCD")).as_deref(),
        Some("DEL4065_0000ABCD")
    );
    // No serial to tell two panels of one model apart: no identity at all.
    assert_eq!(
        panel_key(Some("DEL"), Some("4065"), Some(""), Some("00000000")),
        None
    );
    assert_eq!(panel_key(None, None, None, None), None);
}

#[test]
fn detection_gives_a_local_monitor_its_panel_key() {
    let layout = local();
    assert_eq!(
        layout.monitor(shared_id()).unwrap().panel_key.as_deref(),
        Some("DEL4065_ABC123")
    );
}

#[test]
fn a_shared_panel_gains_a_source_and_a_remote_only_panel_gets_a_monitor() {
    let layout = with_laptop();

    let shared = layout.monitor(shared_id()).unwrap();
    let remote_dell = remote_source_id(LAPTOP, "DEL4065_ABC123");
    assert_eq!(remote_dell, "DEL4065_ABC123@a1b2c3d4");
    assert_eq!(
        shared.sources,
        vec![shared_id().to_owned(), remote_dell.clone()]
    );
    assert_eq!(
        layout.source(&remote_dell).unwrap().source.host.as_deref(),
        Some(LAPTOP)
    );
    assert_eq!(
        layout.source(&remote_dell).unwrap().source.input_source,
        Some(0x11)
    );

    let panel = layout.monitor(PANEL).unwrap();
    assert_eq!(panel.sources, vec![panel_source()]);
    assert_eq!(
        panel.active_source.as_deref(),
        Some(panel_source().as_str())
    );
    assert_eq!(
        layout.source(&panel_source()).unwrap().monitor,
        PANEL,
        "the source knows its monitor by the monitor's id, not its own"
    );
    assert_eq!(layout.monitors().len(), 3);
}

#[test]
fn a_shared_panel_attached_on_both_machines_shows_this_one_until_told_otherwise() {
    let mut layout = with_laptop();
    assert_eq!(
        layout
            .monitor(shared_id())
            .unwrap()
            .active_source
            .as_deref(),
        Some(shared_id())
    );

    let remote_dell = remote_source_id(LAPTOP, "DEL4065_ABC123");
    layout.set_active_source(shared_id(), Some(remote_dell.clone()));
    layout.resolve_active_sources();
    assert_eq!(
        layout
            .monitor(shared_id())
            .unwrap()
            .active_source
            .as_deref(),
        Some(remote_dell.as_str()),
        "attached on both: the choice stands"
    );
}

#[test]
fn a_shared_panel_attached_on_one_machine_only_shows_that_one() {
    let mut layout = local();
    let mut displays = laptop();
    displays[1].attached = true;
    // The Dell has gone dark on this machine: only the laptop shows it.
    let id = shared_id().to_owned();
    let mut detached = layout.source(&id).unwrap().clone();
    detached.source.attached_to_desktop = false;
    layout.add_or_update_source(detached);
    merge_remote(&mut layout, LAPTOP, "laptop", &displays);

    assert_eq!(
        layout
            .monitor(shared_id())
            .unwrap()
            .active_source
            .as_deref(),
        Some(remote_source_id(LAPTOP, "DEL4065_ABC123").as_str())
    );
}

#[test]
fn zones_follow_the_shared_panels_active_source() {
    let mut layout = with_laptop();
    layout.set_locations_from_system_configuration(false);
    let remote_dell = remote_source_id(LAPTOP, "DEL4065_ABC123");
    let panel = remote_source_id(LAPTOP, "LEN40A0_7");

    // The laptop's desktop runs -1920..1920; this one ends at 4480.
    let x = 4480 + HOST_GAP_PX + 1920;
    let host = Some(LAPTOP.to_owned());

    let shown_here = zone_summary(&compute_zones(&layout));
    assert_eq!(
        shown_here,
        vec![
            (
                shared_id().to_owned(),
                None,
                Rect::new(0.0, 0.0, 2560.0, 1440.0)
            ),
            (
                "SAM1234_XYZ".to_owned(),
                None,
                Rect::new(2560.0, 0.0, 1920.0, 1080.0)
            ),
            (
                panel.clone(),
                host.clone(),
                Rect::new(f64::from(x - 1920), 0.0, 1920.0, 1200.0)
            ),
        ]
    );

    layout.set_active_source(shared_id(), Some(remote_dell.clone()));
    let shown_there = zone_summary(&compute_zones(&layout));
    assert_eq!(
        shown_there,
        vec![
            (
                remote_dell,
                host.clone(),
                Rect::new(f64::from(x), 0.0, 1920.0, 1080.0)
            ),
            (
                "SAM1234_XYZ".to_owned(),
                None,
                Rect::new(2560.0, 0.0, 1920.0, 1080.0)
            ),
            (
                panel,
                host,
                Rect::new(f64::from(x - 1920), 0.0, 1920.0, 1200.0)
            ),
        ],
        "the Dell's zone is now the laptop's, in the laptop's pixels"
    );
}

#[test]
fn a_local_zone_links_to_a_remote_zone_like_to_any_other() {
    let mut layout = with_laptop();
    layout.set_locations_from_system_configuration(false);
    let zones = compute_zones(&layout);
    let samsung = zones
        .zones
        .iter()
        .find(|z| z.device_id.as_deref() == Some("SAM1234_XYZ"))
        .unwrap();
    let targets: Vec<Option<String>> = samsung
        .right_links
        .iter()
        .filter_map(|l| l.target)
        .map(|t| zones.zones[t].host.clone())
        .collect();
    assert_eq!(
        targets,
        vec![Some(LAPTOP.to_owned())],
        "the laptop's panel is placed right of the Samsung, and reached through it"
    );
}

#[test]
fn the_profile_key_changes_with_a_remote_that_brings_a_panel_and_back_without_it() {
    let alone = local();
    let id_alone = alone.compute_id();
    let together = with_laptop();
    let id_together = together.compute_id();
    assert_eq!(id_alone, "DEL4065_ABC123+SAM1234_XYZ");
    assert_eq!(
        id_together, "DEL4065_ABC123+LEN40A0_7+SAM1234_XYZ",
        "the remote-only panel is a monitor of the set; the shared one already was"
    );

    // The laptop leaves: the layout is rebuilt without it.
    assert_eq!(local().compute_id(), id_alone);
}

#[test]
fn a_remote_that_only_shares_panels_keeps_the_profile() {
    let mut layout = local();
    let dell = laptop().remove(1);
    merge_remote(&mut layout, LAPTOP, "laptop", &[dell]);
    assert_eq!(layout.compute_id(), local().compute_id());
}

#[test]
fn merging_a_machine_again_updates_its_sources_in_place() {
    let mut layout = with_laptop();
    let mut again = laptop();
    again[0].width = 2560;
    merge_remote(&mut layout, LAPTOP, "laptop", &again);
    let panel = panel_source();
    assert_eq!(layout.monitors().len(), 3);
    assert_eq!(layout.monitor(PANEL).unwrap().sources, vec![panel.clone()]);
    assert_eq!(layout.source(&panel).unwrap().source.in_pixel.width, 2560.0);
    assert_eq!(layout.monitor(shared_id()).unwrap().sources.len(), 2);
}

#[test]
fn a_remotes_primary_and_pixels_stay_out_of_the_local_desktop() {
    let mut displays = laptop();
    for d in &mut displays {
        d.x += 10_000;
    }
    let mut layout = local();
    merge_remote(&mut layout, LAPTOP, "laptop", &displays);
    assert_eq!(layout.primary_monitor().unwrap().id, shared_id());
    assert_eq!(
        layout.desktop_pixel_bounds(),
        Some(Rect::new(0.0, 0.0, 4480.0, 1440.0))
    );
    let placements = layout.compute_pixel_locations_from_physical(false);
    let mut placed: Vec<&str> = placements.iter().map(|(id, _)| id.as_str()).collect();
    placed.sort_unstable();
    assert_eq!(placed, vec![shared_id(), "SAM1234_XYZ"]);
}

#[test]
fn a_remote_monitor_never_placed_goes_right_of_the_others_top_aligned() {
    let mut layout = with_laptop();
    layout.set_locations_from_system_configuration(false);
    layout.anchor_on_primary();

    let samsung = layout.monitor("SAM1234_XYZ").unwrap();
    let samsung = layout.depth_projection(samsung).unwrap().outside_bounds();
    let panel = layout.monitor(PANEL).unwrap();
    let projection = layout.depth_projection(panel).unwrap();
    let outside = projection.outside_bounds();
    assert!((outside.left() - samsung.right()).abs() < 1e-9);
    assert!((outside.top() - samsung.top()).abs() < 1e-9);
    // Its physical size: the remote's report, the panel having no EDID size here.
    assert_eq!((projection.width, projection.height), (302.0, 188.0));
}

#[test]
fn compaction_moves_remote_monitors_with_the_rest() {
    let mut layout = with_laptop();
    layout.set_locations_from_system_configuration(false);
    let before = layout.monitor(PANEL).unwrap().location();
    layout.set_location(PANEL, before.offset(500.0, 0.0));
    layout.force_compact();
    let after = layout.monitor(PANEL).unwrap().location();
    assert!(
        (after.x - before.x).abs() < 1e-6,
        "the gap closed: {after:?} against {before:?}"
    );
}

#[test]
fn desktops_never_overlap_in_the_engines_pixel_space() {
    let mut layout = with_laptop();
    let mut tower = laptop();
    for d in &mut tower {
        d.panel_key = None;
        d.x -= 5000;
    }
    merge_remote(&mut layout, DESKTOP, "tower", &tower);
    layout.set_locations_from_system_configuration(false);

    let offsets = layout.host_pixel_offsets();
    assert_eq!(
        offsets.iter().map(|o| o.host.as_str()).collect::<Vec<_>>(),
        vec![DESKTOP, LAPTOP],
        "in machine-id order"
    );
    let zones = compute_zones(&layout);
    let rects: Vec<Rect> = zone_summary(&zones).into_iter().map(|z| z.2).collect();
    // This machine's two, the laptop's own panel, and both of the tower's (whose Dell
    // has no serial, so is not the shared one).
    assert_eq!(rects.len(), 5);
    for (i, a) in rects.iter().enumerate() {
        for b in &rects[i + 1..] {
            assert!(
                a.right() <= b.left()
                    || b.right() <= a.left()
                    || a.bottom() <= b.top()
                    || b.bottom() <= a.top(),
                "{a:?} and {b:?} overlap"
            );
        }
    }
}

#[test]
fn a_layout_without_remotes_compiles_to_the_same_document() {
    let mut alone = local();
    alone.set_locations_from_system_configuration(false);
    let mut merged_nothing = local();
    merge_remote(&mut merged_nothing, LAPTOP, "laptop", &[]);
    merged_nothing.set_locations_from_system_configuration(false);

    let xml = compute_zones(&alone).serialize();
    assert_eq!(compute_zones(&merged_nothing).serialize(), xml);
    assert!(!xml.contains("Host"));
}

#[test]
fn only_remote_zones_carry_their_host_in_the_document() {
    let mut layout = with_laptop();
    layout.set_locations_from_system_configuration(false);
    let xml = compute_zones(&layout).serialize();
    let x = 4480 + HOST_GAP_PX + 1920;
    assert_eq!(xml.matches(" Host=").count(), 1);
    assert!(xml.contains(&format!(
        "DeviceId=\"LEN40A0_7@a1b2c3d4\" Host=\"{LAPTOP}\" HostX=\"{x}\" HostY=\"0\">"
    )));
}

#[test]
fn the_hook_reads_back_which_machine_a_point_is_on_and_where_on_it() {
    let mut layout = with_laptop();
    layout.set_locations_from_system_configuration(false);
    let xml = compute_zones(&layout).serialize();
    let mut zones = lbm_zones::ZonesLayout::from_xml(&xml).unwrap();
    // As the evdev router does while its agent is connected: another machine's zones
    // are out of play until then.
    zones.set_remote_enterable(true);
    let x = 4480 + HOST_GAP_PX + 1920;

    let here = zones.host_point(lbm_geom::Point::new(100, 100)).unwrap();
    assert_eq!(here.host, None);
    assert_eq!(here.pixel, lbm_geom::Point::new(100, 100));

    let there = zones
        .host_point(lbm_geom::Point::new(x - 1900, 50))
        .unwrap();
    assert_eq!(there.host, Some(LAPTOP));
    assert_eq!(there.pixel, lbm_geom::Point::new(-1900, 50));

    assert!(zones
        .host_point(lbm_geom::Point::new(4480 + 10, 0))
        .is_none());
}

/// The maintainer's desk: a Dell, a Philips, and a Samsung behind a hardware KVM,
/// which this machine stops detecting when the KVM points at the Windows remote.
fn desk(with_samsung: bool) -> Layout {
    let mut layout = Layout::new(design_options());
    add_monitor(
        &mut layout,
        &output(
            "DP-1",
            0.0,
            2560.0,
            1440.0,
            edid("DEL", "A0BE", "7XK1R83", 597.0, 336.0),
        ),
    );
    add_monitor(
        &mut layout,
        &output(
            "DP-2",
            2560.0,
            1920.0,
            1080.0,
            edid("PHL", "0927", "UK02113005123", 527.0, 296.0),
        ),
    );
    if with_samsung {
        add_monitor(
            &mut layout,
            &output(
                "HDMI-A-1",
                4480.0,
                3840.0,
                2160.0,
                edid("SAM", "E035", "H1AK500000", 698.0, 393.0),
            ),
        );
    }
    layout
}

/// The Samsung as the Windows remote reports it: its device id there, and the panel
/// key of its EDID (serial string `H1AK500000`, binary serial 0).
fn windows_samsung() -> RemoteMonitor {
    remote(
        r"MONITOR\SAME035\{4d36e96e-e325-11ce-bfc1-08002be10318}\0010",
        r"\\.\DISPLAY1",
        Some("SAME035_H1AK500000"),
        0,
        3840,
        2160,
    )
}

#[test]
fn the_layout_id_is_the_same_whichever_machine_shows_a_kvm_switched_panel() {
    let here = desk(true);
    assert_eq!(
        here.monitor("SAME035_H1AK500000")
            .unwrap()
            .panel_key
            .as_deref(),
        Some("SAME035_H1AK500000"),
        "on Linux the local id is the panel key"
    );

    let mut there = desk(false);
    merge_remote(&mut there, LAPTOP, "windows", &[windows_samsung()]);

    assert_eq!(
        there.compute_id(),
        "DELA0BE_7XK1R83+PHL0927_UK02113005123+SAME035_H1AK500000"
    );
    assert_eq!(there.compute_id(), here.compute_id());
    let samsung = there.monitor("SAME035_H1AK500000").unwrap();
    let source = remote_source_id(LAPTOP, &windows_samsung().id);
    assert_eq!(samsung.sources, vec![source.clone()]);
    assert_eq!(samsung.active_source.as_deref(), Some(source.as_str()));
    assert_eq!(
        samsung.model, "SAME035",
        "the same model as here, so its stored size applies too"
    );
}

#[test]
fn a_remote_display_without_a_panel_key_keeps_its_source_id_as_monitor_id() {
    let mut layout = local();
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[remote("eDP-1", "eDP-1", None, 0, 1920, 1080)],
    );
    let id = remote_source_id(LAPTOP, "eDP-1");
    assert_eq!(layout.monitor(&id).unwrap().sources, vec![id.clone()]);
}

#[test]
fn identical_twins_of_a_remote_get_the_panel_key_once_and_their_source_id_after() {
    // Two panels reporting the same serial, on the remote only.
    let twins = vec![
        remote(
            "TWIN-A",
            "DP-1",
            Some("ACR0620_FAKE24000001"),
            0,
            1920,
            1080,
        ),
        remote(
            "TWIN-B",
            "DP-2",
            Some("ACR0620_FAKE24000001"),
            1920,
            1920,
            1080,
        ),
    ];
    let mut layout = local();
    merge_remote(&mut layout, LAPTOP, "laptop", &twins);

    let first = layout.monitor("ACR0620_FAKE24000001").unwrap();
    assert_eq!(first.sources, vec![remote_source_id(LAPTOP, "TWIN-A")]);
    let second = remote_source_id(LAPTOP, "TWIN-B");
    assert_eq!(
        layout.monitor(&second).unwrap().sources,
        vec![second.clone()]
    );
    assert_eq!(layout.monitors().len(), 4);

    // Merged again: each keeps its monitor, neither becomes a source of the other.
    merge_remote(&mut layout, LAPTOP, "laptop", &twins);
    assert_eq!(layout.monitors().len(), 4);
    assert_eq!(
        layout.monitor("ACR0620_FAKE24000001").unwrap().sources,
        vec![remote_source_id(LAPTOP, "TWIN-A")]
    );
    assert_eq!(
        layout.monitor(&second).unwrap().sources,
        vec![second.clone()]
    );
}

#[test]
fn a_remote_twin_of_a_local_panel_never_takes_the_local_monitors_id() {
    // The Dell's key is taken here, and the laptop has two panels reporting it.
    let mut layout = local();
    let twins = vec![
        remote("A", "HDMI-1", Some(shared_id()), 0, 1920, 1080),
        remote("B", "HDMI-2", Some(shared_id()), 1920, 1920, 1080),
    ];
    merge_remote(&mut layout, LAPTOP, "laptop", &twins);

    assert_eq!(
        layout.monitor(shared_id()).unwrap().sources,
        vec![shared_id().to_owned(), remote_source_id(LAPTOP, "A")],
        "the first one is the shared panel"
    );
    let b = remote_source_id(LAPTOP, "B");
    assert_eq!(layout.monitor(&b).unwrap().sources, vec![b.clone()]);
    assert_eq!(layout.monitors().len(), 3);
}

#[test]
fn a_panel_two_remotes_report_is_one_monitor_named_by_its_key() {
    let mut layout = local();
    merge_remote(&mut layout, DESKTOP, "tower", &[windows_samsung()]);
    merge_remote(&mut layout, LAPTOP, "laptop", &[windows_samsung()]);
    let samsung = layout.monitor("SAME035_H1AK500000").unwrap();
    assert_eq!(
        samsung.sources,
        vec![
            remote_source_id(DESKTOP, &windows_samsung().id),
            remote_source_id(LAPTOP, &windows_samsung().id)
        ]
    );
    assert_eq!(layout.monitors().len(), 3);
}

/// A Samsung Odyssey G80SD gives each input its own product code (E035 on DisplayPort,
/// E031 on HDMI) under one name and one serial string: this machine on its DisplayPort
/// input, the laptop on its HDMI input, see one panel.
fn g80sd_here() -> Layout {
    let mut layout = Layout::new(design_options());
    let mut edid = edid("SAM", "E035", "H1AK500000", 697.0, 392.0);
    edid.model = Some("Odyssey G80SD".to_owned());
    add_monitor(&mut layout, &output("DP-1", 0.0, 3840.0, 2160.0, edid));
    layout
}

fn g80sd_there(name: &str) -> RemoteMonitor {
    let mut display = remote(
        "SAME031_H1AK500000",
        "HDMI-1",
        Some("SAME031_H1AK500000"),
        0,
        3840,
        2160,
    );
    display.model_name = Some(name.to_owned());
    display.panel_identity =
        lbm_layout::model::panel_identity(Some("SAM"), Some(name), Some("H1AK500000"));
    display
}

#[test]
fn a_panel_seen_through_two_inputs_with_two_product_codes_is_one_monitor() {
    let mut layout = g80sd_here();
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );

    assert_eq!(layout.monitors().len(), 1);
    let monitor = &layout.monitors()[0];
    assert_eq!(monitor.panel_key.as_deref(), Some("SAME035_H1AK500000"));
    assert_eq!(
        monitor.sources,
        [
            "SAME035_H1AK500000".to_owned(),
            remote_source_id(LAPTOP, "SAME031_H1AK500000")
        ]
    );
}

#[test]
fn another_model_with_the_same_serial_string_is_another_monitor() {
    let mut layout = g80sd_here();
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G70D")],
    );

    assert_eq!(layout.monitors().len(), 2);
}

#[test]
fn the_panel_identity_needs_a_name_and_a_serial_string() {
    assert_eq!(
        lbm_layout::model::panel_identity(Some("SAM"), Some("Odyssey G80SD"), Some("H1AK500000"))
            .as_deref(),
        Some("SAM/13:Odyssey G80SD_H1AK500000")
    );
    assert_eq!(
        lbm_layout::model::panel_identity(Some("SAM"), Some(""), Some("H1AK500000")),
        None
    );
    assert_eq!(
        lbm_layout::model::panel_identity(Some("SAM"), Some("Odyssey G80SD"), Some(" ")),
        None
    );
    assert_eq!(
        lbm_layout::model::panel_identity(None, Some("x"), Some("y")),
        None
    );
}

/// Two local monitors sharing one panel identity (two inputs of one panel plugged in
/// here, `E035` and `E031`): the remote display goes to the one with its exact panel
/// key, whichever comes first in the layout.
#[test]
fn the_exact_panel_key_wins_over_a_shared_panel_identity_in_either_order() {
    for codes in [["E035", "E031"], ["E031", "E035"]] {
        let mut layout = Layout::new(design_options());
        for (i, code) in codes.iter().enumerate() {
            let mut edid = edid("SAM", code, "H1AK500000", 697.0, 392.0);
            edid.model = Some("Odyssey G80SD".to_owned());
            let connector = format!("DP-{}", i + 1);
            add_monitor(
                &mut layout,
                &output(&connector, 3840.0 * i as f64, 3840.0, 2160.0, edid),
            );
        }
        assert_eq!(layout.monitors().len(), 2, "{codes:?}");

        merge_remote(
            &mut layout,
            LAPTOP,
            "laptop",
            &[g80sd_there("Odyssey G80SD")],
        );

        let source = remote_source_id(LAPTOP, "SAME031_H1AK500000");
        let holder = layout
            .monitors()
            .iter()
            .find(|m| m.sources.contains(&source))
            .unwrap();
        assert_eq!(holder.id, "SAME031_H1AK500000", "{codes:?}");
        assert_eq!(layout.monitors().len(), 2, "{codes:?}");
    }
}

/// A local `E031` and a remote announcing two inputs of one panel, `E035` and `E031`,
/// under one panel identity: the remote's `E031` joins the local `E031` whichever the
/// remote lists first, and its `E035` becomes a monitor of its own.
#[test]
fn the_exact_panel_keys_of_a_remotes_whole_batch_win_in_either_order() {
    let there_e035 = {
        let mut d = g80sd_there("Odyssey G80SD");
        d.id = "SAME035_H1AK500000".to_owned();
        d.panel_key = Some("SAME035_H1AK500000".to_owned());
        d.pnp_code = Some("SAME035".to_owned());
        d
    };
    let there_e031 = g80sd_there("Odyssey G80SD");
    for batch in [
        [there_e035.clone(), there_e031.clone()],
        [there_e031.clone(), there_e035.clone()],
    ] {
        let mut layout = Layout::new(design_options());
        let mut edid = edid("SAM", "E031", "H1AK500000", 697.0, 392.0);
        edid.model = Some("Odyssey G80SD".to_owned());
        add_monitor(&mut layout, &output("HDMI-1", 0.0, 3840.0, 2160.0, edid));

        merge_remote(&mut layout, LAPTOP, "laptop", &batch);

        let order: Vec<_> = batch.iter().map(|d| d.id.clone()).collect();
        let local = layout.monitor("SAME031_H1AK500000").unwrap();
        assert_eq!(
            local.sources,
            [
                "SAME031_H1AK500000".to_owned(),
                remote_source_id(LAPTOP, "SAME031_H1AK500000")
            ],
            "{order:?}"
        );
        assert_eq!(layout.monitors().len(), 2, "{order:?}");
        assert!(
            layout
                .monitors()
                .iter()
                .any(|m| m.sources == [remote_source_id(LAPTOP, "SAME035_H1AK500000")]),
            "{order:?}"
        );
    }
}

#[test]
fn the_panel_identity_keeps_the_name_and_the_serial_apart() {
    let identity =
        |name, serial| lbm_layout::model::panel_identity(Some("SAM"), Some(name), Some(serial));
    assert_ne!(identity("LCD_27", "A1"), identity("LCD", "27_A1"));
}

/// The G80SD's DisplayPort input as a remote reports it.
fn g80sd_displayport_there() -> RemoteMonitor {
    let mut display = remote(
        "SAME035_H1AK500000",
        "DP-1",
        Some("SAME035_H1AK500000"),
        3840,
        3840,
        2160,
    );
    display.model_name = Some("Odyssey G80SD".to_owned());
    display.panel_identity =
        lbm_layout::model::panel_identity(Some("SAM"), Some("Odyssey G80SD"), Some("H1AK500000"));
    display
}

/// Who holds each source of `layout`, sorted.
fn holders(layout: &Layout) -> Vec<(String, Vec<String>)> {
    let mut holders: Vec<(String, Vec<String>)> = layout
        .monitors()
        .iter()
        .map(|m| (m.id.clone(), m.sources.clone()))
        .collect();
    holders.sort();
    holders
}

/// Two units of one model with one placeholder serial string here, the remote on an
/// input of either with another product code: nothing tells which, so the remote's
/// display gets a monitor of its own rather than a source on the wrong screen.
#[test]
fn a_panel_identity_shared_by_two_local_monitors_attaches_to_neither() {
    let mut layout = Layout::new(design_options());
    for (i, connector) in ["DP-1", "DP-2"].iter().enumerate() {
        let mut edid = edid("SAM", "E035", "H1AK500000", 697.0, 392.0);
        edid.model = Some("Odyssey G80SD".to_owned());
        add_monitor(
            &mut layout,
            &output(connector, 3840.0 * i as f64, 3840.0, 2160.0, edid),
        );
    }

    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );

    assert_eq!(layout.monitors().len(), 3);
    let source = remote_source_id(LAPTOP, "SAME031_H1AK500000");
    let holder = layout
        .monitors()
        .iter()
        .find(|m| m.sources.contains(&source))
        .unwrap();
    assert_eq!(holder.sources, [source]);
}

/// A remote merged again gets what a first merge of its new batch would give: its
/// HDMI display took the panel by identity while alone, and gives it back to its
/// DisplayPort display of exact key when that one comes.
#[test]
fn merging_a_remote_again_reconsiders_what_its_displays_took_by_identity() {
    let mut layout = g80sd_here();
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    assert_eq!(layout.monitors().len(), 1);

    let both = [g80sd_there("Odyssey G80SD"), g80sd_displayport_there()];
    merge_remote(&mut layout, LAPTOP, "laptop", &both);

    let mut fresh = g80sd_here();
    merge_remote(&mut fresh, LAPTOP, "laptop", &both);
    assert_eq!(holders(&layout), holders(&fresh));
    let local = layout.monitor("SAME035_H1AK500000").unwrap();
    assert_eq!(
        local.sources,
        [
            "SAME035_H1AK500000".to_owned(),
            remote_source_id(LAPTOP, "SAME035_H1AK500000")
        ]
    );
    let active = local.active_source.as_ref().unwrap();
    assert!(local.sources.contains(active), "{active}");
}

const G80SD: &str = "SAM/13:Odyssey G80SD_H1AK500000";

/// The G80SD shown by both machines, the laptop on HDMI: what this machine remembers of
/// it then.
fn g80sd_remembered() -> lbm_layout::model::PanelMemory {
    let mut layout = g80sd_here();
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    assert!(layout.remember_panel_ids());
    assert!(!layout.remember_panel_ids(), "nothing new the second time");
    layout.panels.clone()
}

/// What choosing to keep the G80SD's inputs apart stores over `memory`, the choice made
/// while both machines show it: under the panel keys of both its inputs.
fn g80sd_kept_apart(memory: lbm_layout::model::PanelMemory) -> lbm_layout::model::PanelMemory {
    let mut merged = g80sd_here();
    merged.panels = memory;
    merge_remote(
        &mut merged,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    let monitor = merged.monitor("SAME035_H1AK500000").unwrap();
    assert_eq!(monitor.sources.len(), 2, "merged when chosen");
    lbm_layout::model::with_inputs_separate(&merged.panels, &merged, monitor, true)
}

/// The input switch takes the DisplayPort input off this machine: only the laptop shows
/// the panel now, through its HDMI input of another product code. The monitor keeps the
/// id it had while both showed it, and the layout its id, hence its profile.
#[test]
fn a_shared_panel_keeps_its_id_when_this_machines_input_goes() {
    let panels = g80sd_remembered();
    assert_eq!(
        panels.get(G80SD).and_then(|s| s.id.as_deref()),
        Some("SAME035_H1AK500000")
    );
    let mut shared = g80sd_here();
    merge_remote(
        &mut shared,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );

    let mut there_only = Layout::new(design_options());
    there_only.panels = panels;
    merge_remote(
        &mut there_only,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );

    let ids: Vec<&str> = there_only
        .monitors()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, ["SAME035_H1AK500000"]);
    assert_eq!(there_only.compute_id(), shared.compute_id());
}

/// Without a memory the remote's display is named as before, by its own input.
#[test]
fn a_panel_never_shared_is_named_by_the_input_that_shows_it() {
    let mut there_only = Layout::new(design_options());
    merge_remote(
        &mut there_only,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    assert_eq!(there_only.monitors()[0].id, "SAME031_H1AK500000");
}

/// The remembered id is a name like the others: never one a monitor of the layout
/// holds, here another panel whose key happens to give it that id.
#[test]
fn a_remembered_id_a_monitor_already_holds_is_passed_over() {
    let mut layout = Layout::new(design_options());
    layout.panels = g80sd_remembered();
    let mut other = edid("SAM", "E035", "H1AK500000", 697.0, 392.0);
    other.model = Some("Odyssey G70D".to_owned());
    add_monitor(&mut layout, &output("DP-1", 0.0, 3840.0, 2160.0, other));
    assert!(layout.monitor("SAME035_H1AK500000").is_some());

    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    assert_eq!(layout.monitors().len(), 2);
    assert!(layout.monitor("SAME031_H1AK500000").is_some());
}

/// Two local twins of one panel key, the remote's input on the first: which of them the
/// id belongs to is not something to remember for later.
#[test]
fn the_id_of_a_panel_with_a_twin_is_not_remembered() {
    let mut layout = Layout::new(design_options());
    for (i, connector) in ["DP-1", "DP-2"].iter().enumerate() {
        add_monitor(
            &mut layout,
            &output(
                connector,
                2560.0 * i as f64,
                2560.0,
                1440.0,
                edid("DEL", "4065", "ABC123", 597.0, 336.0),
            ),
        );
    }
    let dell = remote(
        "DEL4065_ABC123",
        "HDMI-1",
        Some("DEL4065_ABC123"),
        0,
        1920,
        1080,
    );
    merge_remote(&mut layout, LAPTOP, "laptop", &[dell]);
    assert!(layout.monitors().iter().any(|m| m.sources.len() == 2));

    assert!(!layout.remember_panel_ids());
    assert!(layout.panels.is_empty());
}

/// The panel in picture-by-picture: each machine shows half of it through its own
/// input. With its inputs kept apart, each is a monitor of its own with its zone;
/// merged, the laptop's half would be a source that is not active, and have none.
#[test]
fn a_panel_whose_inputs_are_kept_apart_is_a_monitor_and_a_zone_per_input() {
    let merged = {
        let mut layout = g80sd_here();
        merge_remote(
            &mut layout,
            LAPTOP,
            "laptop",
            &[g80sd_there("Odyssey G80SD")],
        );
        layout
    };
    assert_eq!(compute_zones(&merged).main_zones.len(), 1);

    let mut layout = g80sd_here();
    layout.panels = g80sd_kept_apart(g80sd_remembered());
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );

    assert_eq!(
        holders(&layout),
        [
            (
                remote_source_id(LAPTOP, "SAME031_H1AK500000"),
                vec![remote_source_id(LAPTOP, "SAME031_H1AK500000")]
            ),
            (
                "SAME035_H1AK500000".to_owned(),
                vec!["SAME035_H1AK500000".to_owned()]
            ),
        ]
    );
    layout.set_locations_from_system_configuration(false);
    let zones = zone_summary(&compute_zones(&layout));
    assert_eq!(zones.len(), 2, "{zones:?}");
    assert!(zones
        .iter()
        .any(|(_, host, _)| host.as_deref() == Some(LAPTOP)));
    // Nothing shared, nothing new to remember; the choice itself stays.
    assert!(!layout.remember_panel_ids());
    assert!(lbm_layout::model::keeps_inputs_separate(
        &layout.panels,
        Some("SAME035_H1AK500000"),
    ));
}

/// Kept apart, the remote's input is named by its source, with this machine's input
/// gone too: the id remembered was the merged monitor's, which is now this machine's
/// half.
#[test]
fn a_panel_kept_apart_names_the_remote_input_by_itself() {
    let mut layout = Layout::new(design_options());
    layout.panels = g80sd_kept_apart(g80sd_remembered());
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    assert_eq!(
        layout.monitors()[0].id,
        remote_source_id(LAPTOP, "SAME031_H1AK500000")
    );
}

/// The ids of the monitors of `layout`, sorted.
fn monitor_ids(layout: &Layout) -> Vec<String> {
    let mut ids: Vec<String> = layout.monitors().iter().map(|m| m.id.clone()).collect();
    ids.sort();
    ids
}

/// One EDID on both inputs, kept apart: this machine's half holds the panel's own id.
/// Its input switched away, the remote's half keeps its name rather than take that id,
/// which would load the merged panel's profile while the panel is still split.
#[test]
fn a_half_kept_apart_keeps_its_name_when_this_machines_input_goes() {
    let mut both = local();
    both.set_keep_inputs_separate(shared_id(), true);
    let panels = both.panels.clone();
    merge_remote(&mut both, LAPTOP, "laptop", &laptop());
    let remote_half = remote_source_id(LAPTOP, "DEL4065_ABC123");
    assert!(both.monitor(shared_id()).is_some());
    assert!(both.monitor(&remote_half).is_some());

    let mut there_only = Layout::new(design_options());
    there_only.panels = panels;
    merge_remote(&mut there_only, LAPTOP, "laptop", &laptop());
    assert!(there_only.monitor(&remote_half).is_some());
    assert!(there_only.monitor(shared_id()).is_none());
}

/// The panel shown only by the laptop again keeps the model it was calibrated under
/// while this machine showed it, not the one of the HDMI input's product code: its size,
/// hence its zone, stays.
#[test]
fn a_shared_panel_keeps_its_model_when_this_machines_input_goes() {
    let panels = g80sd_remembered();
    assert_eq!(
        panels.get(G80SD).and_then(|s| s.model.as_deref()),
        Some("SAME035")
    );
    let mut there_only = Layout::new(design_options());
    there_only.panels = panels;
    merge_remote(
        &mut there_only,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    assert_eq!(there_only.monitors()[0].model, "SAME035");
}

/// Only this machine's EDID gives a model name: the halves match by panel key, and
/// their identities differ. Kept apart from the merged monitor, both halves say so,
/// and either merges them again.
#[test]
fn either_half_of_an_exact_key_match_undoes_the_split() {
    let merged = with_laptop();
    let monitor = merged.monitor(shared_id()).unwrap();
    assert!(monitor.panel_identity.is_some());
    let memory = lbm_layout::model::with_inputs_separate(&merged.panels, &merged, monitor, true);

    let mut split = local();
    split.panels = memory.clone();
    merge_remote(&mut split, LAPTOP, "laptop", &laptop());
    let remote_half = remote_source_id(LAPTOP, "DEL4065_ABC123");
    let half = split.monitor(&remote_half).unwrap();
    assert!(split.keeps_inputs_separate(split.monitor(shared_id()).unwrap()));
    assert!(split.keeps_inputs_separate(half));

    let merged_again = lbm_layout::model::with_inputs_separate(&memory, &split, half, false);
    assert!(merged_again.is_empty(), "{merged_again:?}");
}

/// Two units of one model, with one placeholder serial string but product codes that
/// tell them apart, both shared with the laptop: keeping one's inputs apart leaves the
/// other merged.
#[test]
fn keeping_one_panels_inputs_apart_leaves_its_twin_merged() {
    let units = |layout: &mut Layout| {
        for (i, product) in ["E035", "E036"].iter().enumerate() {
            let mut edid = edid("SAM", product, "H1AK500000", 697.0, 392.0);
            edid.model = Some("Odyssey G80SD".to_owned());
            let connector = format!("DP-{}", i + 1);
            add_monitor(
                layout,
                &output(&connector, 3840.0 * i as f64, 3840.0, 2160.0, edid),
            );
        }
    };
    let there: Vec<RemoteMonitor> = ["E035", "E036"]
        .iter()
        .map(|product| {
            let key = format!("SAM{product}_H1AK500000");
            let mut display = remote(&key, "HDMI-1", Some(&key), 0, 3840, 2160);
            display.model_name = Some("Odyssey G80SD".to_owned());
            display.panel_identity = lbm_layout::model::panel_identity(
                Some("SAM"),
                Some("Odyssey G80SD"),
                Some("H1AK500000"),
            );
            display
        })
        .collect();
    let mut merged = Layout::new(design_options());
    units(&mut merged);
    merge_remote(&mut merged, LAPTOP, "laptop", &there);
    assert_eq!(merged.monitors().len(), 2);
    let first = merged.monitor("SAME035_H1AK500000").unwrap();
    let memory = lbm_layout::model::with_inputs_separate(&merged.panels, &merged, first, true);

    let mut split = Layout::new(design_options());
    split.panels = memory;
    units(&mut split);
    merge_remote(&mut split, LAPTOP, "laptop", &there);
    assert_eq!(
        monitor_ids(&split),
        [
            "SAME035_H1AK500000".to_owned(),
            remote_source_id(LAPTOP, "SAME035_H1AK500000"),
            "SAME036_H1AK500000".to_owned(),
        ]
    );
    assert_eq!(
        split.monitor("SAME036_H1AK500000").unwrap().sources.len(),
        2
    );
}

/// One input here, two displays of the remote claiming the same panel by identity,
/// neither by its key: which is the input of the panel known here is not known. Neither
/// joins it, whatever the remote's order.
#[test]
fn two_remote_displays_of_one_identity_join_no_monitor() {
    let mut other = g80sd_there("Odyssey G80SD");
    other.id = "SAME032_H1AK500000".to_owned();
    other.panel_key = Some("SAME032_H1AK500000".to_owned());
    other.pnp_code = Some("SAME032".to_owned());
    other.connector = "HDMI-2".to_owned();
    for displays in [
        [g80sd_there("Odyssey G80SD"), other.clone()],
        [other.clone(), g80sd_there("Odyssey G80SD")],
    ] {
        let mut layout = g80sd_here();
        merge_remote(&mut layout, LAPTOP, "laptop", &displays);
        assert_eq!(
            layout.monitor("SAME035_H1AK500000").unwrap().sources,
            ["SAME035_H1AK500000"]
        );
        assert_eq!(layout.monitors().len(), 3);
    }
}

/// This machine's input gone, the remote reports both of the panel's other inputs, the
/// one this machine's id came from among them: each is named by its own input, in either
/// order, rather than the first taking the remembered id.
#[test]
fn a_remembered_id_two_displays_claim_goes_to_neither() {
    let mut displayport = g80sd_displayport_there();
    displayport.x = 0;
    for displays in [
        [g80sd_there("Odyssey G80SD"), displayport.clone()],
        [displayport.clone(), g80sd_there("Odyssey G80SD")],
    ] {
        let mut layout = Layout::new(design_options());
        layout.panels = g80sd_remembered();
        merge_remote(&mut layout, LAPTOP, "laptop", &displays);
        assert_eq!(
            monitor_ids(&layout),
            ["SAME031_H1AK500000", "SAME035_H1AK500000"]
        );
    }
}

/// Each half of a panel kept apart is calibrated under a model of its own: a half's
/// size set to half the panel's must leave the whole panel's model, which the merged
/// layout uses, alone.
#[test]
fn the_halves_of_a_panel_kept_apart_have_models_of_their_own() {
    let mut layout = local();
    layout.set_keep_inputs_separate(shared_id(), true);
    merge_remote(&mut layout, LAPTOP, "laptop", &laptop());
    let remote_half = remote_source_id(LAPTOP, "DEL4065_ABC123");
    let models: Vec<String> = [shared_id(), remote_half.as_str()]
        .iter()
        .map(|id| layout.monitor(id).unwrap().model.clone())
        .collect();
    assert_eq!(
        models,
        [
            lbm_layout::model::split_model_code("DEL4065", shared_id()),
            lbm_layout::model::split_model_code("DEL4065", &remote_half),
        ]
    );
    assert_eq!(
        lbm_layout::model::panel_model_code(&models[0]),
        "DEL4065",
        "what the hardware reports"
    );
    // A second merge, as the window's, gives them the same models, not split again.
    merge_remote(&mut layout, LAPTOP, "laptop", &laptop());
    assert_eq!(layout.monitor(shared_id()).unwrap().model, models[0]);

    // Merged, the panel is the whole one again.
    let merged = with_laptop();
    assert_eq!(merged.monitor(shared_id()).unwrap().model, "DEL4065");
}

/// The master's only output is the panel it shares, its input switched to the remote:
/// the panel is the remote's monitor, and no made-up local output joins it.
#[test]
fn no_fallback_output_while_a_remote_shows_a_screen() {
    let mut layout = Layout::new(design_options());
    lbm_layout::linux::populate_merged(
        &mut layout,
        &[],
        |layout| merge_remote(layout, LAPTOP, "laptop", &[g80sd_there("Odyssey G80SD")]),
        |_| Ok::<(), ()>(()),
    )
    .unwrap();
    assert_eq!(monitor_ids(&layout), ["SAME031_H1AK500000"]);

    let mut alone = Layout::new(design_options());
    lbm_layout::linux::populate_merged(&mut alone, &[], |_| {}, |_| Ok::<(), ()>(())).unwrap();
    assert_eq!(monitor_ids(&alone), ["FALLBACK"]);
}

/// Kept apart holds for a panel whose inputs share one EDID too: same panel key on both
/// machines, which would merge it otherwise.
#[test]
fn a_panel_of_one_panel_key_can_be_kept_apart_too() {
    // Remembered by this machine's monitor's key, or by the remote display's (here the
    // fixture's remote has no identity, so the two differ): either keeps them apart.
    let local_key = local()
        .monitor(shared_id())
        .unwrap()
        .panel_key
        .clone()
        .unwrap();
    for key in [local_key.as_str(), "DEL4065_ABC123"] {
        let mut layout = local();
        layout.set_keep_inputs_separate(key, true);
        merge_remote(&mut layout, LAPTOP, "laptop", &laptop());

        assert_eq!(
            layout.monitor(shared_id()).unwrap().sources.len(),
            1,
            "{key}"
        );
        assert!(
            layout
                .monitors()
                .iter()
                .any(|m| m.sources == [remote_source_id(LAPTOP, "DEL4065_ABC123")]),
            "{key}"
        );
    }
}

#[test]
fn an_entry_with_nothing_left_to_say_is_dropped() {
    let mut layout = Layout::new(design_options());
    assert!(layout.set_keep_inputs_separate(G80SD, true));
    assert!(!layout.set_keep_inputs_separate(G80SD, true));
    assert!(layout.set_keep_inputs_separate(G80SD, false));
    assert!(layout.panels.is_empty());
}

/// The panel kept apart, its DisplayPort input then gone from this machine: merging it
/// again through the HDMI half still seen clears the choice under the DisplayPort key
/// too, and the panel is one monitor again when DisplayPort comes back (#849 review).
#[test]
fn the_half_still_seen_merges_the_panel_again_under_every_input() {
    let memory = g80sd_kept_apart(g80sd_remembered());
    let mut there_only = Layout::new(design_options());
    there_only.panels = memory.clone();
    merge_remote(
        &mut there_only,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD")],
    );
    let half = there_only.monitors()[0].clone();
    assert!(there_only.keeps_inputs_separate(&half));

    let merged = lbm_layout::model::with_inputs_separate(&memory, &there_only, &half, false);
    assert!(
        !merged
            .values()
            .any(|s| s.keep_inputs_separate || !s.inputs.is_empty()),
        "{merged:?}"
    );
    let mut both = g80sd_here();
    both.panels = merged;
    merge_remote(&mut both, LAPTOP, "laptop", &[g80sd_there("Odyssey G80SD")]);
    assert_eq!(both.monitors().len(), 1);
}

/// A second G80SD, of the same placeholder serial string hence the same identity, plugged
/// in after the first one's inputs were kept apart: the choice was stored under the first
/// one's inputs, and the second stays one monitor (#849 review).
#[test]
fn a_twin_connected_after_the_choice_stays_merged() {
    let memory = g80sd_kept_apart(g80sd_remembered());
    assert!(
        !memory.get(G80SD).is_some_and(|s| s.keep_inputs_separate),
        "not under the identity"
    );
    let mut layout = g80sd_here();
    layout.panels = memory;
    let mut twin_edid = edid("SAM", "E036", "H1AK500000", 697.0, 392.0);
    twin_edid.model = Some("Odyssey G80SD".to_owned());
    add_monitor(
        &mut layout,
        &output("DP-2", 3840.0, 3840.0, 2160.0, twin_edid),
    );
    let mut twin_there = g80sd_there("Odyssey G80SD");
    twin_there.id = "SAME036_H1AK500000".to_owned();
    twin_there.connector = "HDMI-2".to_owned();
    twin_there.panel_key = Some("SAME036_H1AK500000".to_owned());
    twin_there.pnp_code = Some("SAME036".to_owned());
    merge_remote(
        &mut layout,
        LAPTOP,
        "laptop",
        &[g80sd_there("Odyssey G80SD"), twin_there],
    );
    assert_eq!(layout.monitors().len(), 3, "{:?}", monitor_ids(&layout));
    assert_eq!(
        layout.monitor("SAME036_H1AK500000").unwrap().sources.len(),
        2
    );
}

/// A panel whose two inputs give one panel key (a binary serial, no serial string, so
/// no identity) but different ids here (a Windows id carries the EDID checksum, which
/// differs between them): the id remembered for it is found by that key, and the
/// layout keeps its id when this machine's input goes (#849 review).
#[test]
fn an_id_is_remembered_by_the_panel_key_where_there_is_no_identity() {
    let mut there = remote("DP-1", "DP-1", Some("SAM0E35_01000E00"), 0, 3840, 2160);
    there.local_id = Some("SAM0E35_0_0_44".to_owned());
    let mut memory = lbm_layout::model::PanelMemory::new();
    memory.insert(
        "SAM0E35_01000E00".to_owned(),
        lbm_layout::model::PanelSettings {
            id: Some("SAM0E35_0_0_41".to_owned()),
            model: Some("SAM0E35".to_owned()),
            ..Default::default()
        },
    );
    let mut layout = Layout::new(design_options());
    layout.panels = memory;
    merge_remote(&mut layout, LAPTOP, "laptop", &[there]);
    assert_eq!(monitor_ids(&layout), ["SAM0E35_0_0_41"]);
}

/// Shown by both machines, the G80SD is remembered under the keys of both its inputs as
/// well as under its identity: an input that gives no model name, hence no identity, is
/// still recognised.
#[test]
fn a_shared_panel_is_remembered_under_each_of_its_inputs() {
    let memory = g80sd_remembered();
    for key in [G80SD, "SAME035_H1AK500000", "SAME031_H1AK500000"] {
        assert_eq!(
            memory.get(key).and_then(|s| s.id.as_deref()),
            Some("SAME035_H1AK500000"),
            "{key}"
        );
    }
}

/// One pair of inputs kept apart, by exact key, and another pair joined by identity
/// only: the display kept apart claims nothing, and leaves the identity to the one
/// display that can join by it (#849 review).
#[test]
fn a_display_kept_apart_takes_no_part_in_a_match_by_identity() {
    let mut layout = g80sd_here();
    let mut twin_edid = edid("SAM", "E036", "H1AK500000", 697.0, 392.0);
    twin_edid.model = Some("Odyssey G80SD".to_owned());
    add_monitor(
        &mut layout,
        &output("DP-2", 3840.0, 3840.0, 2160.0, twin_edid),
    );
    layout.set_keep_inputs_separate("SAME035_H1AK500000", true);
    // The first panel's own EDID on the remote too, kept apart; the second one's HDMI.
    let mut exact = g80sd_there("Odyssey G80SD");
    exact.id = "SAME035_H1AK500000".to_owned();
    exact.panel_key = Some("SAME035_H1AK500000".to_owned());
    exact.pnp_code = Some("SAME035".to_owned());
    let mut other = g80sd_there("Odyssey G80SD");
    other.connector = "HDMI-2".to_owned();
    for displays in [
        [exact.clone(), other.clone()],
        [other.clone(), exact.clone()],
    ] {
        let mut merged = layout.clone();
        merge_remote(&mut merged, LAPTOP, "laptop", &displays);
        assert_eq!(merged.monitors().len(), 3, "{:?}", monitor_ids(&merged));
        assert_eq!(
            merged.monitor("SAME036_H1AK500000").unwrap().sources.len(),
            2
        );
    }
}

/// The remote reports two inputs of the panel, one giving no model name: the id
/// remembered under the identity is the one the other is named by itself, and it never
/// goes to the first, whatever the remote's order (#849 review).
#[test]
fn a_remembered_id_is_never_taken_from_the_display_it_names() {
    let mut memory = lbm_layout::model::PanelMemory::new();
    memory.insert(
        G80SD.to_owned(),
        lbm_layout::model::PanelSettings {
            id: Some("SAME035_H1AK500000".to_owned()),
            model: Some("SAME035".to_owned()),
            ..Default::default()
        },
    );
    let mut nameless = g80sd_displayport_there();
    nameless.x = 0;
    nameless.model_name = None;
    nameless.panel_identity = None;
    for displays in [
        [g80sd_there("Odyssey G80SD"), nameless.clone()],
        [nameless.clone(), g80sd_there("Odyssey G80SD")],
    ] {
        let mut layout = Layout::new(design_options());
        layout.panels = memory.clone();
        merge_remote(&mut layout, LAPTOP, "laptop", &displays);
        assert_eq!(
            monitor_ids(&layout),
            ["SAME031_H1AK500000", "SAME035_H1AK500000"]
        );
    }
}

/// The panel kept apart and the other machine away, the panel still in
/// picture-by-picture: this machine's half keeps the model of its own, and an edit of
/// it never reaches the whole panel's (#849 review).
#[test]
fn a_half_kept_apart_keeps_its_model_while_the_other_machine_is_away() {
    let mut layout = Layout::new(design_options());
    layout.set_keep_inputs_separate(shared_id(), true);
    lbm_layout::linux::populate_merged(
        &mut layout,
        &[output(
            "DP-1",
            0.0,
            2560.0,
            1440.0,
            edid("DEL", "4065", "ABC123", 597.0, 336.0),
        )],
        |_| {},
        |_| Ok::<(), ()>(()),
    )
    .unwrap();
    assert_eq!(
        layout.monitor(shared_id()).unwrap().model,
        lbm_layout::model::split_model_code("DEL4065", shared_id())
    );

    // Nor does a scale or a place saved on it: the layout of the half is another
    // profile than the whole panel's, though the monitor is the same one by its id.
    let mut whole = Layout::new(design_options());
    lbm_layout::linux::populate_merged(
        &mut whole,
        &[output(
            "DP-1",
            0.0,
            2560.0,
            1440.0,
            edid("DEL", "4065", "ABC123", 597.0, 336.0),
        )],
        |_| {},
        |_| Ok::<(), ()>(()),
    )
    .unwrap();
    assert_eq!(whole.id, shared_id());
    assert_eq!(layout.id, format!("{}~apart", shared_id()));
}

/// A master with no output of its own, two screens of a remote shown and nothing placed
/// yet: they are placed side by side, not one over the other at the origin (#849
/// review).
#[test]
fn without_a_screen_here_the_remotes_screens_are_still_placed() {
    let mut layout = Layout::new(design_options());
    let displays = [
        remote("A", "HDMI-1", Some("AAA0001_1"), 0, 1920, 1080),
        remote("B", "HDMI-2", Some("BBB0002_2"), 1920, 1920, 1080),
    ];
    lbm_layout::linux::populate_merged(
        &mut layout,
        &[],
        |layout| merge_remote(layout, LAPTOP, "laptop", &displays),
        |_| Ok::<(), ()>(()),
    )
    .unwrap();
    let locations: Vec<f64> = layout
        .monitors()
        .iter()
        .map(|m| layout.depth_projection(m).unwrap().x)
        .collect();
    assert_eq!(locations.len(), 2);
    assert!((locations[0] - locations[1]).abs() > 100.0, "{locations:?}");
}

/// No output here and a remote whose only display is detached: nothing is on a desktop,
/// and the fallback output gives the layout its zone, as without remotes; with no
/// backend answering, the fallback output stands for this machine's screens whatever
/// the remotes show (#849 review).
#[test]
fn the_fallback_output_comes_when_nothing_is_on_a_desktop_or_nothing_answers() {
    let mut detached = g80sd_there("Odyssey G80SD");
    detached.attached = false;
    let mut layout = Layout::new(design_options());
    lbm_layout::linux::populate_merged(
        &mut layout,
        &[],
        |layout| merge_remote(layout, LAPTOP, "laptop", &[detached.clone()]),
        |_| Ok::<(), ()>(()),
    )
    .unwrap();
    assert!(monitor_ids(&layout).contains(&"FALLBACK".to_owned()));
    assert_eq!(compute_zones(&layout).main_zones.len(), 1);

    let mut unknown = Layout::new(design_options());
    lbm_layout::linux::populate_merged(
        &mut unknown,
        &lbm_layout::linux::reported_or_fallback(None),
        |layout| merge_remote(layout, LAPTOP, "laptop", &[g80sd_there("Odyssey G80SD")]),
        |_| Ok::<(), ()>(()),
    )
    .unwrap();
    assert_eq!(
        monitor_ids(&unknown),
        ["FALLBACK".to_owned(), "SAME031_H1AK500000".to_owned()]
    );
}

/// Twins reporting one panel key on both machines, one of them split before the other
/// was connected: the choice, stored under that key, cannot say which of them it was
/// made for, and both pairs merge as they do without it, rather than both split (#849
/// review).
#[test]
fn twins_of_one_key_on_both_machines_merge_whatever_was_chosen_for_that_key() {
    let dell = |connector: &str, x: f64| {
        output(
            connector,
            x,
            2560.0,
            1440.0,
            edid("DEL", "4065", "ABC123", 597.0, 336.0),
        )
    };
    let build = |kept_apart: bool| {
        let mut layout = Layout::new(design_options());
        if kept_apart {
            layout.set_keep_inputs_separate(shared_id(), true);
        }
        lbm_layout::linux::populate_merged(
            &mut layout,
            &[dell("DP-1", 0.0), dell("DP-3", 2560.0)],
            |layout| {
                merge_remote(
                    layout,
                    LAPTOP,
                    "laptop",
                    &[
                        remote("A", "HDMI-1", Some(shared_id()), 0, 1920, 1080),
                        remote("B", "HDMI-2", Some(shared_id()), 1920, 1920, 1080),
                    ],
                )
            },
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        let mut monitors: Vec<(String, Vec<String>, String)> = layout
            .monitors()
            .iter()
            .map(|m| (m.id.clone(), m.sources.clone(), m.model.clone()))
            .collect();
        monitors.sort();
        monitors
    };
    let merged = build(false);
    assert!(
        merged.iter().any(|(_, sources, _)| sources.len() == 2),
        "{merged:?}"
    );
    assert_eq!(build(true), merged);
}

/// A panel learnt through three inputs, two of them shown when its inputs are kept
/// apart: the third is kept apart with them, so that its half, when it comes back, is
/// one whose choice can be cleared rather than one merged again with no choice of its
/// own (#849 review).
#[test]
fn keeping_a_panel_apart_takes_the_inputs_learnt_for_it_that_are_away() {
    let mut layout = with_laptop();
    let id = shared_id().to_owned();
    for key in [shared_id(), "DEL4066_ABC123"] {
        layout.panels.insert(
            key.to_owned(),
            lbm_layout::model::PanelSettings {
                id: Some(id.clone()),
                model: Some("DEL4065".to_owned()),
                ..Default::default()
            },
        );
    }
    // Learnt for another panel: not this one's.
    layout.panels.insert(
        "LEN40A1_8".to_owned(),
        lbm_layout::model::PanelSettings {
            id: Some("LEN40A1_8".to_owned()),
            ..Default::default()
        },
    );
    let monitor = layout.monitor(&id).unwrap().clone();
    let memory = lbm_layout::model::with_inputs_separate(&layout.panels, &layout, &monitor, true);
    let third = memory.get("DEL4066_ABC123").expect("kept");
    assert!(third.keep_inputs_separate);
    assert!(third.inputs.contains(&"DEL4066_ABC123".to_owned()));
    assert!(third.inputs.contains(&id));
    assert!(!memory["LEN40A1_8"].keep_inputs_separate);

    // Merged again from either, all three are.
    let merged = lbm_layout::model::with_inputs_separate(&memory, &layout, &monitor, false);
    assert!(
        merged.values().all(|s| !s.keep_inputs_separate),
        "{merged:?}"
    );
}

/// Two inputs learnt for one panel, both on the remote now and none here: the id they
/// both remember is taken by neither, whichever the remote lists first, rather than by
/// the first one (#849 review).
#[test]
fn a_remembered_id_two_inputs_would_take_goes_to_neither() {
    let mut memory = lbm_layout::model::PanelMemory::new();
    for key in ["DEL4065_ABC123", "DEL4066_ABC123"] {
        memory.insert(
            key.to_owned(),
            lbm_layout::model::PanelSettings {
                id: Some("DEL4067_ABC123".to_owned()),
                model: Some("DEL4067".to_owned()),
                ..Default::default()
            },
        );
    }
    let a = remote("A", "HDMI-1", Some("DEL4065_ABC123"), 0, 1920, 1080);
    let b = remote("B", "HDMI-2", Some("DEL4066_ABC123"), 1920, 1920, 1080);
    let mut seen = Vec::new();
    for displays in [[a.clone(), b.clone()], [b, a]] {
        let mut layout = Layout::new(design_options());
        layout.panels = memory.clone();
        merge_remote(&mut layout, LAPTOP, "laptop", &displays);
        let ids = monitor_ids(&layout);
        assert!(!ids.contains(&"DEL4067_ABC123".to_owned()), "{ids:?}");
        seen.push(ids);
    }
    assert_eq!(seen[0], seen[1]);
}

/// A display whose first remembered id it cannot have (another display's own id) goes on
/// to its next, which another display remembers too: counted as contested all the same,
/// whatever the remote's order (#849 review).
#[test]
fn a_remembered_id_a_display_would_reach_through_its_second_choice_is_contested_too() {
    let mut memory = lbm_layout::model::PanelMemory::new();
    let mut remember = |key: &str, id: &str| {
        memory.insert(
            key.to_owned(),
            lbm_layout::model::PanelSettings {
                id: Some(id.to_owned()),
                ..Default::default()
            },
        );
    };
    remember("DEL4065_A1", "DEL4066_B1");
    remember("DEL/U2720Q/A1", "DEL4099_Z");
    remember("DEL4066_B1", "DEL4099_Z");
    let mut a = remote("A", "HDMI-1", Some("DEL4065_A1"), 0, 1920, 1080);
    a.panel_identity = Some("DEL/U2720Q/A1".to_owned());
    let b = remote("B", "HDMI-2", Some("DEL4066_B1"), 1920, 1920, 1080);
    let mut seen = Vec::new();
    for displays in [[a.clone(), b.clone()], [b, a]] {
        let mut layout = Layout::new(design_options());
        layout.panels = memory.clone();
        merge_remote(&mut layout, LAPTOP, "laptop", &displays);
        let ids = monitor_ids(&layout);
        // B's by its exact key, which goes before A's fallback, whatever the order.
        assert!(ids.contains(&"DEL4099_Z".to_owned()), "{ids:?}");
        seen.push(ids);
    }
    assert_eq!(seen[0], seen[1]);
}

/// Two displays, each with its own exact key remembering an id, and the first with an
/// identity fallback learnt with the second's id: each takes its exact id, and the
/// fallback it does not need takes nothing from the other (#849 review: it reserved the
/// second's id, which then took another and lost its profile).
#[test]
fn an_exact_id_goes_before_another_displays_unused_fallback() {
    let mut memory = lbm_layout::model::PanelMemory::new();
    let mut remember = |key: &str, id: &str| {
        memory.insert(
            key.to_owned(),
            lbm_layout::model::PanelSettings {
                id: Some(id.to_owned()),
                ..Default::default()
            },
        );
    };
    remember("DEL4065_A1", "DEL4065_41");
    remember("DEL/U2720Q/A1", "DEL4066_42");
    remember("DEL4066_B1", "DEL4066_42");
    let mut a = remote("A", "HDMI-1", Some("DEL4065_A1"), 0, 1920, 1080);
    a.panel_identity = Some("DEL/U2720Q/A1".to_owned());
    let b = remote("B", "HDMI-2", Some("DEL4066_B1"), 1920, 1920, 1080);
    for displays in [[a.clone(), b.clone()], [b, a]] {
        let mut layout = Layout::new(design_options());
        layout.panels = memory.clone();
        merge_remote(&mut layout, LAPTOP, "laptop", &displays);
        assert_eq!(
            monitor_ids(&layout),
            ["DEL4065_41".to_owned(), "DEL4066_42".to_owned()]
        );
    }
}

/// A panel kept apart, an unrelated machine merged first, then one showing two twins of
/// the panel: the choice names no one panel any more, and the local monitor is the whole
/// panel again — its model and the layout's id with it — as it is with the twins'
/// machine merged first (#849 review).
#[test]
fn twins_merged_after_another_machine_leave_no_half_behind() {
    let unrelated = [remote("P", "eDP-1", Some("LEN40A0_7"), 0, 1920, 1080)];
    let twins = [
        remote("A", "HDMI-1", Some("DEL4065_ABC123"), 0, 1920, 1080),
        remote("B", "HDMI-2", Some("DEL4065_ABC123"), 1920, 1920, 1080),
    ];
    let mut ids = Vec::new();
    for twins_first in [false, true] {
        let mut layout = local();
        layout.set_keep_inputs_separate(shared_id(), true);
        let mut merges = [(LAPTOP, &unrelated[..]), (DESKTOP, &twins[..])];
        if twins_first {
            merges.reverse();
        }
        for (machine, displays) in merges {
            merge_remote(&mut layout, machine, machine, displays);
        }
        let monitor = layout.monitor(shared_id()).unwrap();
        assert_eq!(monitor.model, "DEL4065", "twins_first: {twins_first}");
        layout.id = layout.compute_id();
        assert!(!layout.id.contains("~apart"), "{}", layout.id);
        ids.push(layout.id.clone());
    }
    assert_eq!(ids[0], ids[1]);
}

/// A panel kept apart, shown by one machine, and two twins of its key on another: the
/// choice names no one panel, and the layout is the one made without it, whichever
/// machine is merged first. Weighed per machine, the one merged before the twins' kept
/// its display apart: one order changed a monitor's id, the other made four monitors
/// (#849 review).
#[test]
fn twins_on_one_machine_undo_the_choice_for_every_machine_whatever_the_order() {
    let alone = [remote("L", "HDMI-1", Some("DEL4065_ABC123"), 0, 1920, 1080)];
    let twins = [
        remote("A", "HDMI-1", Some("DEL4065_ABC123"), 0, 1920, 1080),
        remote("B", "HDMI-2", Some("DEL4065_ABC123"), 1920, 1920, 1080),
    ];
    let build = |kept_apart: bool, twins_first: bool| {
        let mut layout = local();
        if kept_apart {
            layout.set_keep_inputs_separate(shared_id(), true);
        }
        let mut machines = [(LAPTOP, LAPTOP, &alone[..]), (DESKTOP, DESKTOP, &twins[..])];
        if twins_first {
            machines.reverse();
        }
        merge_remotes(&mut layout, &machines);
        layout.id = layout.compute_id();
        let mut monitors: Vec<(String, Vec<String>, String)> = layout
            .monitors()
            .iter()
            .map(|m| {
                let mut sources = m.sources.clone();
                sources.sort();
                (m.id.clone(), sources, m.model.clone())
            })
            .collect();
        monitors.sort();
        (layout.id.clone(), monitors)
    };
    let without = build(false, false);
    assert_eq!(
        build(false, true),
        without,
        "without the choice, the order is no matter"
    );
    for twins_first in [false, true] {
        assert_eq!(
            build(true, twins_first),
            without,
            "twins_first: {twins_first}"
        );
    }
}

/// An input seen with the panel's, on one monitor two machines showed (the laptop on
/// the Dell's other input, which reports another product code): remembered so, and kept
/// apart with the panel once the laptop is away, its half then has a choice to clear.
/// Another model of the maker with the same serial string, remembered with an id of its
/// own and never seen with the panel, is not taken for one of its inputs (#849 review).
#[test]
fn keeping_a_panel_apart_takes_an_input_seen_with_it_and_no_lookalike() {
    let identity = lbm_layout::model::panel_identity(Some("DEL"), Some("DEL 4065"), Some("ABC123"));
    let mut other_input = remote("D", "HDMI-1", Some("DEL4067_ABC123"), 0, 2560, 1440);
    other_input.panel_identity = identity;
    let mut layout = local();
    merge_remote(&mut layout, LAPTOP, "laptop", &[other_input]);
    let id = shared_id().to_owned();
    assert_eq!(
        layout.input_keys(layout.monitor(&id).unwrap()),
        ["DEL4065_ABC123", "DEL4067_ABC123"],
        "one monitor, by identity"
    );
    assert!(layout.remember_panel_ids());
    assert_eq!(
        layout.panels["DEL4067_ABC123"].seen_with,
        ["DEL4065_ABC123"]
    );
    assert_eq!(
        layout.panels["DEL4065_ABC123"].seen_with,
        ["DEL4067_ABC123"]
    );
    assert!(!layout.remember_panel_ids(), "learnt once");

    // The laptop away; another Dell model with the same serial string learnt meanwhile.
    let mut alone = local();
    alone.panels = layout.panels.clone();
    alone.panels.insert(
        "DEL4099_ABC123".to_owned(),
        lbm_layout::model::PanelSettings {
            id: Some("DEL4099_ABC123".to_owned()),
            ..Default::default()
        },
    );
    // The input away remembers an older model of its own product code.
    alone.panels.get_mut("DEL4067_ABC123").unwrap().model = Some("DEL4067".to_owned());
    let monitor = alone.monitor(&id).unwrap().clone();
    let memory = lbm_layout::model::with_inputs_separate(&alone.panels, &alone, &monitor, true);
    assert!(memory["DEL4067_ABC123"].keep_inputs_separate, "{memory:?}");
    assert!(!memory["DEL4099_ABC123"].keep_inputs_separate, "{memory:?}");
    // Every input of the group remembers the model the merged panel is calibrated
    // under, which its half starts from when it comes back alone (#849 review).
    assert_eq!(memory["DEL4067_ABC123"].model.as_deref(), Some("DEL4065"));
    assert_eq!(memory["DEL4065_ABC123"].model.as_deref(), Some("DEL4065"));
    assert_eq!(memory["DEL4099_ABC123"].model, None);
}
