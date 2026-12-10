# Release naming

How a release is tagged and named decides which installed versions offer it as an
update. This is not cosmetic, and the reason is in code that can no longer be changed.

## The rule

An updater stays within its own major. A release of a later major is announced to the
user, with a link to its page, and is never the update the application proposes: moving
from 5.x to 6.x replaces the C# application with the Rust one, and that is the user's
choice.

5.7 applies the rule itself (`ReleaseCatalog`, on `master`), and so does 6.x towards 7.x
(`update::choose` in `lbm-agent`, on `v6`). Everything installed before 5.7 does not.

## What the installed versions do

All of them read `https://api.github.com/repos/mgth/LittleBigMouse/releases`.

| Installed | Reads | Stops at |
| --- | --- | --- |
| 4.x to 5.3.0 | only the first entry of the list, pre-releases included, by its **name**, as it is | a name that is not a bare number such as `5.7.0` |
| 5.4.0 to 5.6.0 | the first published, non-prerelease entry with a file, by its **name**, else by its **tag**, a leading `v` dropped | a name *and* a tag that are both unreadable |

Both then offer whatever they read, whatever its major, and download the release's
**first** file.

## The naming that follows

| Line | Tag | Release name | Files |
| --- | --- | --- | --- |
| 5.x | `v5.7.0` | `5.7.0` | the installer and nothing else |
| 6.x and later | `lbm-6.0.0` | `LittleBigMouse 6.0.0` | free |

- A 5.x release keeps the form every installed version reads, so that they all get the
  fixes. It carries the installer alone because 5.4.0 to 5.6.0 run its first file.
- A release from 6.0 on has a tag and a name that **no** installed version reads as a
  version. 5.4.0 to 5.6.0 skip it and fall back on the newest 5.x; 4.x to 5.3.0 see
  nothing while it is on top of the list.

Naming a 6.x release `6.0.0`, or tagging it `v6.0.0`, hands it to every 5.x user as an
ordinary update. Both workflows refuse it: the 5.x one only releases a `v5.*` tag, the
6.x one only runs on `lbm-*` tags and checks the name and the tag with the parser the
installed versions use. A release is published by hand from a draft: do not rename it
there.

`ReleaseCatalogTests` (on `master`) holds frozen copies of both installed updaters and
proves all of the above against them.

## Order of publication

- 4.x to 5.3.0 read only the top of the list. A 6.x release on top, a beta included,
  hides the 5.x releases from them until a 5.x release sits above it. A 5.x release
  that these versions should receive needs some time on top, alone.
- The order of the list is GitHub's, and it is not the order of publication: a
  release's `created_at` follows the tagged commit (v5.0-beta4.1 was "created" the day
  after it was published). After publishing, read the top of the list rather than assume
  it: `gh api repos/mgth/LittleBigMouse/releases --jq '.[0].tag_name'`.
- When a 5.x release is published after 6.0 exists, it must not become the repository's
  "latest" release: untick *Set as the latest release* when publishing the draft.
