# Repository notes for agents and reviewers

## Accepted risks

Known defects the maintainer has accepted for now, each with the issue that tracks its
fix. A review that finds one of these again reports it as an accepted risk rather than a
blocking finding. A new variant that goes beyond the description below is a new finding.

### Display changes are not transactions (tracked in #864)

The agent's checks, its writes to the displays and its adoption of the result are not
one transaction. Pull request #849 added guards around the races between them: a display
lock, Start generations, a count of display changes, a commit made again on the current
layout, and a rollback. Further races remain. Their fix is a design change, with one owner
of the displays that serializes read → check → write → adopt, not another guard.
Accepted on 2026-12-12:

1. **A rejected topology edit can survive in the resident layout.** Two cases:
   - On Linux, a first `xrandr` write fails after the edit was adopted.
   - On Windows, the rollback depends on which profile is active when it runs. After a
     detach it skips the original profile. After a rebuild under the same id it can put
     back older bounds over a newer detection.

   Review thread: https://github.com/mgth/LittleBigMouse/pull/849#discussion_r4886793380
2. **Per-monitor edits made during a Windows topology change are overwritten.** An edit
   such as a calibration name, saved between the validation and the commit of the
   change, or after the commit, is overwritten by the commit or by the rollback.
   Review thread: https://github.com/mgth/LittleBigMouse/pull/849#discussion_r4890600989
3. **A deferred Start around a display change.** Three cases:
   - A Start queued during a detach is acknowledged and then lost, when the new profile
     loads disabled.
   - A Start sent right after the detach answer can still load the zones of the desktop
     as it was before.
   - Suspension is not checked again after the gap prologue's read and before it moves
     the outputs.

   Review thread: https://github.com/mgth/LittleBigMouse/pull/849#discussion_r4890600996

None of these has been exercised on real hardware or on Windows.
