//! Detaching a hidden screen (docs/multi-pc.md, "Detaching a hidden screen"): a panel
//! several machines show, with `DetachWhenHidden`, is part of the desktop of the machine
//! it shows only. Each other machine has its output to it detached, so that no desktop
//! goes on over a screen nobody sees — the primary role, the windows and the panels on
//! it move to the screens left, as when it is unplugged.
//!
//! Choosing a source (`SetActiveSource`) then goes in three steps:
//!
//! 1. the output of the machine chosen is attached, asked even when the layout has it
//!    attached, and the rest waits until its machine says so: the monitor then has a
//!    signal to show on that input, and a machine that cannot attach it leaves the panel
//!    where it was, the choice given up;
//! 2. the monitor's input is switched, as without the option (`crate::input_switch`, a
//!    remote macro, or nothing: a monitor that follows the signal by itself);
//! 3. the outputs of the other machines are detached, once the switch went well — at once
//!    when there is nothing to switch.
//!
//! A machine changes its own outputs only: a remote's is changed by its agent, asked
//! with `SetOutput`. Only a choice changes an output, or the option turned off, which
//! attaches them again; never a display event: a panel detaching cannot set off another
//! change. In doubt an output stays attached: a desktop over a hidden screen is a
//! nuisance, a panel no machine shows any more is a user without a screen.

use lbm_layout::model::{Layout, Monitor, PhysicalSource};
use lbm_layout::remote::remote_source_id;

use crate::peers::RemoteScreens;

/// The machine whose output to a panel is changed, and how it names that output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Side {
    /// This machine: its connector (Linux) or monitor interface path (Windows), what
    /// `World::change_output` takes.
    Local { connector: String },
    /// A remote, by the `Id` of its `PeerDisplay`.
    Remote { machine_id: String, display: String },
}

/// What choosing a source of a panel that detaches its hidden machines asks of outputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputSwap {
    /// The output of the source chosen, attached first. Asked even when the layout has it
    /// attached already: the layout is behind the outputs (it may be detaching, or its
    /// machine be gone), and nothing is detached before its machine has said it is there.
    pub attach: Side,
    /// What to detach once the switch went well: the panel's other machines.
    pub detach: Vec<Hidden>,
    /// The source shown until now, given back when the choice cannot be made good.
    pub previous: Option<String>,
}

/// A source its panel does not show any more, and the output that carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hidden {
    pub source: String,
    pub side: Side,
}

/// What choosing `source` on `monitor` asks of outputs, `previous` being the source shown
/// until now. `None` when the panel does not detach its hidden machines, or when nothing
/// is to change. Refused when the output of `source` is not known (its machine is not
/// linked, or does not report that display): it could not be attached.
pub fn plan(
    layout: &Layout,
    remotes: &[RemoteScreens],
    monitor: &str,
    source: &str,
    previous: Option<&str>,
) -> Result<Option<OutputSwap>, String> {
    let Some(panel) = layout.monitor(monitor) else {
        return Ok(None);
    };
    if !panel.detach_when_hidden
        || layout.is_virtual()
        || !panel.sources.iter().any(|s| s == source)
    {
        return Ok(None);
    }
    let detach: Vec<Hidden> = others(layout, remotes, panel, source, true);
    let attached = layout
        .source(source)
        .is_some_and(|s| s.source.attached_to_desktop);
    if previous == Some(source) && attached && detach.is_empty() {
        return Ok(None);
    }
    let attach = side(layout, remotes, source).ok_or_else(|| {
        let (why, _) = unasked(layout, remotes, source);
        format!("{why}: its output to {monitor} cannot be attached")
    })?;
    Ok(Some(OutputSwap {
        attach,
        detach,
        previous: previous.map(str::to_owned),
    }))
}

/// The outputs to `monitor` of the machines it does not show, attached or not as far as
/// the layout knows (it is behind: one may be detaching): what turning the option off is
/// to attach again. None when it is off. Refused while the layout has a source of a remote
/// whose link was just lost, or which just stopped reporting that display: it could not be asked, and once the option is off nothing
/// would.
pub fn hidden(
    layout: &Layout,
    remotes: &[RemoteScreens],
    monitor: &str,
) -> Result<Vec<Hidden>, String> {
    let shown = layout
        .monitor(monitor)
        .filter(|panel| panel.detach_when_hidden && !layout.is_virtual())
        .and_then(|panel| Some((panel, panel.active_source.as_deref()?)));
    let Some((panel, shown)) = shown else {
        return Ok(Vec::new());
    };
    let unknown = elsewhere(layout, panel, shown)
        .find(|s| s.source.host.is_some() && side(layout, remotes, &s.source.id).is_none());
    if let Some(s) = unknown {
        let (why, once) = unasked(layout, remotes, &s.source.id);
        return Err(format!(
            "{why}: its output to {monitor} cannot be attached again; try again once {once}"
        ));
    }
    Ok(others(layout, remotes, panel, shown, false))
}

/// Whether the inputs of the sources `a` and `b` are two, `None` while one is not known.
pub fn inputs_apart(layout: &Layout, a: &str, b: &str) -> Option<bool> {
    let input = |id: &str| layout.source(id).and_then(|s| s.source.input_source);
    Some(input(a)? != input(b)?)
}

/// The sources of `panel` on other machines than `source`'s whose outputs are known; those
/// on their desktops only, when `attached`.
fn others(
    layout: &Layout,
    remotes: &[RemoteScreens],
    panel: &Monitor,
    source: &str,
    attached: bool,
) -> Vec<Hidden> {
    elsewhere(layout, panel, source)
        .filter(|s| !attached || s.source.attached_to_desktop)
        .filter_map(|s| {
            Some(Hidden {
                source: s.source.id.clone(),
                side: side(layout, remotes, &s.source.id)?,
            })
        })
        .collect()
}

/// The sources of `panel` on other machines than `source`'s; none when it is not known.
fn elsewhere<'a>(
    layout: &'a Layout,
    panel: &'a Monitor,
    source: &str,
) -> impl Iterator<Item = &'a PhysicalSource> {
    let chosen = layout.source(source).map(|s| &s.source.host);
    panel
        .sources
        .iter()
        .filter_map(|id| layout.source(id))
        .filter(move |s| chosen.is_some_and(|chosen| s.source.host != *chosen))
}

/// Whether `source` is to be detached from `monitor` as things are now: a panel that
/// detaches its hidden machines, still shared, and showing another source. Asked again
/// right before a detach: the option, the choice or the machines may have changed while
/// the switch was under way.
pub fn hides(layout: &Layout, monitor: &str, source: &str) -> bool {
    let Some(panel) = layout.monitor(monitor) else {
        return false;
    };
    let host = |id: &str| layout.source(id).map(|s| s.source.host.clone());
    panel.detach_when_hidden
        && !layout.is_virtual()
        && panel.active_source.as_deref().is_some_and(|shown| {
            shown != source && host(shown).is_some() && host(shown) != host(source)
        })
}

/// Why nothing can be asked of the output of the source `id` ([`side`] has none), and
/// what to wait for.
fn unasked(layout: &Layout, remotes: &[RemoteScreens], id: &str) -> (String, &'static str) {
    let host = layout.source(id).and_then(|s| s.source.host.as_deref());
    let linked = host.is_none_or(|host| remotes.iter().any(|r| r.machine_id == host));
    if linked {
        let why = format!("the machine of {id} no longer reports that display");
        (why, "it does")
    } else {
        (format!("the machine of {id} is not linked"), "it is")
    }
}

/// The machine of the source `id`, and its name for the output.
fn side(layout: &Layout, remotes: &[RemoteScreens], id: &str) -> Option<Side> {
    let source = &layout.source(id)?.source;
    let Some(host) = source.host.as_deref() else {
        let connector = source.interface_path.clone().filter(|c| !c.is_empty())?;
        return Some(Side::Local { connector });
    };
    let display = remotes
        .iter()
        .find(|r| r.machine_id == host)?
        .displays
        .iter()
        .find(|d| remote_source_id(host, &d.id) == id)?;
    Some(Side::Remote {
        machine_id: host.to_owned(),
        display: display.id.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_switch::tests::{desk, LAPTOP};

    fn laptop() -> Side {
        Side::Remote {
            machine_id: LAPTOP.into(),
            display: "HDMI-1".into(),
        }
    }
    fn here() -> Side {
        Side::Local {
            connector: "DP-1".into(),
        }
    }

    fn left(source: &str, side: Side) -> Hidden {
        Hidden {
            source: source.into(),
            side,
        }
    }

    #[test]
    fn a_source_is_hidden_only_while_its_panel_shows_another_machine() {
        let mut d = desk(true, true, true);
        d.layout.set_active_source(&d.dell, Some(d.there.clone()));
        assert!(!hides(&d.layout, &d.dell, &d.here), "not asked for");
        d.layout.set_detach_when_hidden(&d.dell, true);
        assert!(hides(&d.layout, &d.dell, &d.here));
        assert!(!hides(&d.layout, &d.dell, &d.there), "the one shown");
        assert!(!hides(&d.layout, "unplugged", &d.here));
        d.layout.set_active_source(&d.dell, None);
        assert!(!hides(&d.layout, &d.dell, &d.here), "nothing shown instead");
    }

    #[test]
    fn nothing_changes_unless_the_panel_detaches_its_hidden_machines() {
        let d = desk(true, true, true);
        assert_eq!(
            plan(&d.layout, &d.remotes, &d.dell, &d.there, Some(&d.here)),
            Ok(None)
        );
        assert_eq!(hidden(&d.layout, &d.remotes, &d.dell), Ok(vec![]));
    }

    #[test]
    fn the_machine_chosen_is_always_attached_first_and_the_others_go_after() {
        let choose = |d: &crate::input_switch::tests::Desk, source: &str, previous: &str| {
            plan(&d.layout, &d.remotes, &d.dell, source, Some(previous))
        };
        let swap = |attach, detach, previous: &str| {
            Ok(Some(OutputSwap {
                attach,
                detach,
                previous: Some(previous.to_owned()),
            }))
        };
        // Both on their desktops, as far as the layout knows: asked all the same.
        let mut d = desk(true, true, true);
        d.layout.set_detach_when_hidden(&d.dell, true);
        assert_eq!(
            choose(&d, &d.there, &d.here),
            swap(laptop(), vec![left(&d.here, here())], &d.here)
        );
        // This machine detached earlier: brought back first, the laptop goes after.
        let mut d = desk(true, false, true);
        d.layout.set_detach_when_hidden(&d.dell, true);
        assert_eq!(
            choose(&d, &d.here, &d.there),
            swap(here(), vec![left(&d.there, laptop())], &d.there)
        );
        // Chosen while this machine is gone already: nothing more to detach.
        assert_eq!(
            choose(&d, &d.there, &d.here),
            swap(laptop(), vec![], &d.here)
        );
        // The laptop detached: asked to attach; this machine goes once it shows.
        let mut d = desk(true, true, false);
        d.layout.set_detach_when_hidden(&d.dell, true);
        assert_eq!(
            choose(&d, &d.there, &d.here),
            swap(laptop(), vec![left(&d.here, here())], &d.here)
        );
        // Chosen again while shown, the other gone: nothing to do.
        assert_eq!(choose(&d, &d.here, &d.here), Ok(None));
        // The laptop unlinked meanwhile: refused, this machine keeps the panel.
        d.remotes.clear();
        assert!(choose(&d, &d.there, &d.here).is_err());
    }

    #[test]
    fn turning_the_option_off_brings_back_what_it_detached() {
        // Whatever the layout says of the laptop, which may be detaching.
        for attached in [false, true] {
            let mut d = desk(true, true, attached);
            d.layout.set_active_source(&d.dell, Some(d.here.clone()));
            assert_eq!(hidden(&d.layout, &d.remotes, &d.dell), Ok(vec![]));
            d.layout.set_detach_when_hidden(&d.dell, true);
            assert_eq!(
                hidden(&d.layout, &d.remotes, &d.dell),
                Ok(vec![left(&d.there, laptop())])
            );
            // That display just gone, or its link, the layout not rebuilt yet: it could
            // not be asked, and why is said.
            let refused = |d: &crate::input_switch::tests::Desk, why: &str| {
                let off = hidden(&d.layout, &d.remotes, &d.dell).unwrap_err();
                let chosen = plan(&d.layout, &d.remotes, &d.dell, &d.there, Some(&d.here));
                for said in [off, chosen.unwrap_err()] {
                    assert!(said.contains(why), "{said}");
                }
            };
            d.remotes[0].displays.retain(|d| d.id != "HDMI-1");
            refused(&d, "no longer reports that display");
            d.remotes.clear();
            refused(&d, "is not linked");
        }
    }
}
