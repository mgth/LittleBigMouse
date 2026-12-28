//! The outputs asked back once "Detach from the machine it does not show" is turned off
//! (docs/multi-pc.md, "Detaching a hidden screen"). No later choice attaches them again,
//! so one that does not come back is said to the user (`OutputsStillOff` in the state)
//! until it does.

use std::collections::BTreeMap;
use std::time::Duration;

use lbm_ipc::displays::StillOff;
use tokio::time::Instant;

use crate::output_swap::Side;

/// How long an up to date layout may be behind an output: a detach under way, its report.
const LAYOUT_LAG: Duration = Duration::from_secs(30);

/// An output asked to be attached again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub monitor: String,
    /// The name of the panel.
    pub screen: String,
    pub source: String,
    /// The name of its machine; `None` for this one.
    pub machine: Option<String>,
    pub side: Side,
}

/// The outputs asked back and not answered for yet, and those that may still be off.
#[derive(Debug, Default)]
pub struct Returns {
    /// By the number of the request.
    asked: BTreeMap<u64, Waiting>,
    off: Vec<Off>,
}

#[derive(Debug)]
struct Waiting {
    asked: Asked,
    /// It had its time to answer: what was to be said of that was.
    overdue: bool,
}

#[derive(Debug)]
struct Off {
    asked: Asked,
    error: String,
    /// Since when the layout has been up to date; `None` while it was not when last looked
    /// at: a suspended desktop, here or there, is not read, for as long as it is.
    since: Option<Instant>,
    /// The layout has shown the output off, or its machine gone, since: only then is it
    /// said. One the option never detached may be on all along, and the layout, behind,
    /// may show on one that is not.
    seen_off: bool,
}

impl Returns {
    /// The option of `monitor` was set, on or off: what was asked of its outputs, and said
    /// of them, is past.
    pub fn forget(&mut self, monitor: &str) {
        self.asked.retain(|_, w| w.asked.monitor != monitor);
        self.off.retain(|off| off.asked.monitor != monitor);
    }

    /// `asked` is asked for, as the request numbered `number`.
    pub fn ask(&mut self, number: u64, asked: Asked) {
        let overdue = false;
        self.asked.insert(number, Waiting { asked, overdue });
    }

    /// How attaching the output `side` went: `number` is the request answered, `None` for
    /// this machine's own output, asked for one change at a time.
    pub fn ended(&mut self, side: &Side, number: Option<u64>, result: Result<(), String>) {
        let own = matches!(side, Side::Local { .. });
        let answered = self
            .asked
            .iter()
            .find(|(n, w)| w.asked.side == *side && (own || Some(**n) == number))
            .map(|(n, _)| *n);
        let waited = answered.and_then(|n| self.asked.remove(&n));
        match (result, waited) {
            // Attached, whatever it was asked for.
            (Ok(()), _) => self.off.retain(|off| off.asked.side != *side),
            (Err(error), Some(waited)) => self.failed(waited.asked, &error),
            (Err(_), None) => {}
        }
    }

    /// The request numbered `number` had its time. A late answer is still heard.
    pub fn due(&mut self, number: u64) {
        let Some(waited) = self.asked.get_mut(&number) else {
            return;
        };
        waited.overdue = true;
        let asked = waited.asked.clone();
        self.failed(asked, "the machine did not answer");
    }

    /// The machines linked now, by id: another one will not answer any more.
    pub fn linked(&mut self, linked: &[String]) {
        let gone = |w: &Waiting| matches!(&w.asked.side, Side::Remote { machine_id, .. } if !linked.contains(machine_id));
        let numbers: Vec<u64> = self
            .asked
            .iter()
            .filter(|(_, w)| gone(w))
            .map(|(n, _)| *n)
            .collect();
        for number in numbers {
            let waited = self.asked.remove(&number).expect("listed above");
            if !waited.overdue {
                self.failed(waited.asked, "the link to it was lost before it answered");
            }
        }
    }

    /// Forgets what is said of the machines `known` no longer knows, and of this machine's
    /// output to a monitor `exists` no longer has. A remote's panel may leave the layout
    /// with its link, and its output is off all the same.
    pub fn retain(&mut self, known: impl Fn(&str) -> bool, exists: impl Fn(&str) -> bool) {
        self.off.retain(|off| match &off.asked.side {
            Side::Local { .. } => exists(&off.asked.monitor),
            Side::Remote { machine_id, .. } => known(machine_id),
        });
    }

    /// Tells by the layout which outputs are off, and drops those that are not, or came
    /// back by other means. `attached`: whether an output is on its machine's desktop, by
    /// the layout or, for a source it does not have, by the machine; `None` when neither
    /// says. `up_to_date`: whether what is known of an output is how it is now.
    pub fn settle(
        &mut self,
        attached: impl Fn(&Asked) -> Option<bool>,
        up_to_date: impl Fn(&Asked) -> bool,
    ) {
        self.off.retain_mut(|off| {
            let on = attached(&off.asked) == Some(true);
            if off.seen_off {
                // An old word that it is on takes nothing back.
                return !(on && up_to_date(&off.asked));
            }
            // Before anything else: its time may have passed since this was last looked at.
            if off.since.is_some_and(|since| since.elapsed() >= LAYOUT_LAG) {
                return false;
            }
            off.seen_off = !on;
            if up_to_date(&off.asked) {
                off.since.get_or_insert_with(Instant::now);
            } else {
                off.since = None;
            }
            true
        });
    }

    /// `asked` could not be attached, for `error`.
    fn failed(&mut self, asked: Asked, error: &str) {
        eprintln!(
            "[lbm-agent] {}: the output of {} may still be off: {error}",
            asked.monitor, asked.source
        );
        self.off.retain(|off| off.asked.side != asked.side);
        self.off.push(Off {
            asked,
            error: error.to_owned(),
            since: Some(Instant::now()),
            seen_off: false,
        });
    }

    /// What the frontends are told.
    pub fn current(&self) -> Vec<StillOff> {
        self.off
            .iter()
            .filter(|off| off.seen_off)
            .map(|off| StillOff {
                monitor: off.asked.monitor.clone(),
                screen: off.asked.screen.clone(),
                source: off.asked.source.clone(),
                machine: off.asked.machine.clone(),
                error: off.error.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laptop() -> Asked {
        Asked {
            monitor: "PHL".into(),
            screen: "Philips".into(),
            source: "there".into(),
            machine: Some("laptop".into()),
            side: Side::Remote {
                machine_id: "id".into(),
                display: "P".into(),
            },
        }
    }

    fn asked() -> Returns {
        let mut returns = Returns::default();
        returns.ask(1, laptop());
        returns
    }

    /// What is said once the layout shows the output off.
    fn errors(returns: &mut Returns) -> Vec<String> {
        returns.settle(|_| Some(false), |_| true);
        said(returns)
    }

    fn said(returns: &Returns) -> Vec<String> {
        returns.current().into_iter().map(|off| off.error).collect()
    }

    #[test]
    fn an_output_is_said_off_until_it_is_attached() {
        let side = laptop().side;
        let mut returns = asked();
        // Of another request: none of this one's business.
        returns.ended(&side, Some(9), Err("no".into()));
        assert!(errors(&mut returns).is_empty());
        returns.ended(&side, Some(1), Err("busy".into()));
        assert_eq!(errors(&mut returns), ["busy"]);
        // Attached for a choice since.
        returns.ended(&side, Some(12), Ok(()));
        assert!(errors(&mut returns).is_empty());
    }

    #[test]
    fn a_late_answer_is_the_one_that_counts() {
        let side = laptop().side;
        let mut returns = asked();
        returns.due(1);
        assert_eq!(errors(&mut returns), ["the machine did not answer"]);
        returns.ended(&side, Some(1), Err("busy".into()));
        assert_eq!(errors(&mut returns), ["busy"]);

        let mut returns = asked();
        returns.due(1);
        returns.ended(&side, Some(1), Ok(()));
        returns.due(1);
        assert!(errors(&mut returns).is_empty());
    }

    #[test]
    fn a_link_lost_is_said_once_and_only_while_an_answer_is_waited_for() {
        let mut returns = asked();
        returns.linked(&["id".into()]);
        assert!(errors(&mut returns).is_empty());
        returns.linked(&[]);
        returns.linked(&[]);
        assert_eq!(errors(&mut returns).len(), 1);

        // Overdue, that was said already.
        let mut returns = asked();
        returns.due(1);
        returns.linked(&[]);
        assert_eq!(errors(&mut returns), ["the machine did not answer"]);
    }

    #[test]
    fn an_output_back_by_other_means_is_no_longer_said_off() {
        let mut returns = asked();
        returns.linked(&[]);
        // The layout, behind, still shows it as before it was detached.
        returns.settle(|_| Some(true), |_| true);
        assert!(said(&returns).is_empty());
        returns.settle(|_| None, |_| true);
        assert_eq!(said(&returns).len(), 1);
        returns.settle(|_| Some(false), |_| true);
        assert_eq!(said(&returns).len(), 1);
        returns.settle(|_| Some(true), |_| true);
        assert!(said(&returns).is_empty());
        returns.settle(|_| Some(false), |_| true);
        assert!(said(&returns).is_empty(), "off for another reason");
    }

    /// The option turned off with nothing detached: a failure to attach what is attached is
    /// no news, then or when that output goes for another reason.
    #[tokio::test(start_paused = true)]
    async fn an_output_on_all_along_is_never_said_off() {
        let mut returns = asked();
        returns.ended(&laptop().side, Some(1), Err("suspended".into()));
        returns.settle(|_| Some(true), |_| true);
        assert!(said(&returns).is_empty());
        tokio::time::advance(LAYOUT_LAG).await;
        returns.settle(|_| Some(false), |_| true);
        assert!(said(&returns).is_empty());
    }

    /// The desktop suspended before its layout was rebuilt: what it shows is old, however
    /// long it lasts, and says nothing until it is read again.
    #[tokio::test(start_paused = true)]
    async fn a_suspended_desktop_does_not_make_a_failure_forgotten() {
        let mut returns = asked();
        returns.linked(&[]);
        returns.settle(|_| Some(true), |_| false);
        tokio::time::advance(LAYOUT_LAG * 2).await;
        // Back, and read again since: the laptop is gone.
        let mut gone = asked();
        gone.linked(&[]);
        gone.settle(|_| Some(true), |_| false);
        tokio::time::advance(LAYOUT_LAG * 2).await;
        gone.settle(|_| None, |_| true);
        assert_eq!(said(&gone).len(), 1);
        // Or it is on after all, and the time it has to go starts there.
        returns.settle(|_| Some(true), |_| true);
        tokio::time::advance(LAYOUT_LAG / 2).await;
        returns.settle(|_| Some(true), |_| true);
        assert!(said(&returns).is_empty());
        tokio::time::advance(LAYOUT_LAG / 2).await;
        returns.settle(|_| Some(true), |_| true);
        returns.settle(|_| None, |_| true);
        assert!(said(&returns).is_empty());
    }

    /// Nothing looks at it between two events: its time may have passed long before the one
    /// that makes the layout old.
    #[tokio::test(start_paused = true)]
    async fn a_failure_past_its_time_is_not_revived_by_a_layout_out_of_date() {
        let mut returns = asked();
        returns.ended(&laptop().side, Some(1), Err("suspended".into()));
        returns.settle(|_| Some(true), |_| true);
        tokio::time::advance(LAYOUT_LAG).await;
        returns.settle(|_| Some(true), |_| false);
        returns.settle(|_| None, |_| true);
        assert!(said(&returns).is_empty());
    }

    #[test]
    fn what_is_said_goes_with_the_option_set_again_or_the_machine_unpaired() {
        let mut returns = asked();
        returns.linked(&[]);
        returns.retain(|_| true, |_| false);
        assert_eq!(
            errors(&mut returns).len(),
            1,
            "the panel left with the link"
        );
        returns.retain(|_| false, |_| true);
        assert!(errors(&mut returns).is_empty());

        let mut returns = asked();
        returns.forget("PHL");
        returns.linked(&[]);
        assert!(errors(&mut returns).is_empty());
    }
}
