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
| 5.7 | the newest release of its own major (see above); a later major is only announced | |

All of them read **one page** of the list and never the next: thirty entries for 4.x
to 5.6, a hundred for 5.7. 4.x to 5.6 then offer whatever they read, whatever its
major, and download the release's **first** file. 4.x to 5.3.0 read that first file
before the name, and fail outright on a release with no file at all.

## The naming that follows

| Line | Tag | Release name | Files |
| --- | --- | --- | --- |
| 5.x | `v5.7.0` | `5.7.0` | the installer and nothing else |
| 6.x and later | `lbm-6.0.0` | `LittleBigMouse 6.0.0` | the installer `LittleBigMouse_6.0.0.exe` first; others may follow |

- A 5.x release keeps the form every installed version reads, so that they all get the
  fixes. It carries the installer alone because 5.4.0 to 5.6.0 run its first file.
- A release from 6.0 on has a tag and a name that **no** installed version reads as a
  version. 5.4.0 to 5.6.0 skip it and fall back on the newest 5.x they find on their
  page; 4.x to 5.3.0 see nothing while it is on top of the list.
- A release from 6.0 on carries at least one file, the installer first: a release with
  none breaks the check of 4.x to 5.3.0 outright. The 6.x updater installs the file
  named `LittleBigMouse_<version>.exe` and nothing else; a release without it is not
  offered as an update, and a later major is announced by its page whatever it carries.
  The release workflow uploads the installer alone.

Naming a 6.x release `6.0.0`, or tagging it `v6.0.0`, hands it to every 5.x user as an
ordinary update. Both workflows refuse it: the 5.x one only releases a `v5.*` tag, the
6.x one only runs on `lbm-*` tags, and `LittleBigMouse.Setup/Resolve-ReleaseTag.ps1` (on
`v6`) refuses any tag that is not `lbm-` and a whole semantic version of major 6 or more,
and any name or tag the parser of the installed versions reads. A release is published by hand from a draft: do not rename it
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
- The 5.x fix meant for 5.4.0 to 5.6.0 has to be on the first page of thirty, and be the
  first entry there they can take: published, not a pre-release, with a file, its version
  read from the name and else from the tag (a leading `v` dropped). Thirty 6.x entries
  above it, betas included, hide it from them. After publishing, read the **public** page
  (not `gh api`, whose authenticated page also lists drafts) with their rules:

  ```sh
  curl -s https://api.github.com/repos/mgth/LittleBigMouse/releases | jq -r '
    def ver: if type == "string"
      then (gsub("^\\s+|\\s+$"; "") | sub("^[vV]"; "")) as $t
           | if ($t | test("^[0-9]+(\\.[0-9]+){1,3}$")) then $t else null end
      else null end;
    "4.x-5.3.0 read: \(.[0].name) -> \(.[0].assets[0].name)",
    "5.4.0-5.6.0 take: " + ([.[] | select((.draft or .prerelease) | not)
      | select((.assets | length) > 0)
      | {v: ((.name | ver) // (.tag_name | ver)), file: .assets[0].name}
      | select(.v != null)][0] | "\(.v) -> \(.file)")'
  ```

  Both lines must name the 5.x release and its installer while it is the newest; once a
  6.x release is on top, the first must show a name that is not a version, and the second
  still the 5.x release.

## Accepted risk: a 5.3.0 session that kept an earlier offer

Decided by the maintainer on 2026-12-11, against the alternatives of a separate release
feed for 6.x or a first file that is not an executable.

5.3.0-beta.1 and 5.3.0, and only they, keep one updater for the whole session (a
singleton of their container), and their check stores the address of the list's first
entry's first file *before* reading its name; a name they cannot read leaves the version
found earlier in place. So a user who was offered a 5.x
update, dismissed it, kept the application running until a 6.x release reached the top
of the list, then chose *Check for update* again, sees the 5.x version in the window
while its Update button downloads and runs the 6.x installer.

It takes all four conditions at once, on versions that 5.7 replaces as soon as it is
installed. 4.x and 5.0-beta1 to 5.2.3 build a new updater at each check, and 5.4.0 to
5.6.0 skip what they cannot read: none of them is exposed.
