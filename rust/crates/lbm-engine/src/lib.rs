//! Mouse traversal engine — faithful port of `Engine/MouseEngine`.
//!
//! The algorithm is pure: every OS interaction goes through [`CursorEnv`], so the
//! whole thing runs deterministically under a fake cursor in tests — the primary
//! defense against silent floating-point parity regressions.

pub mod cursor;
pub mod event;
pub mod probe;

// The engine was a module of the hook crate; its code still names its siblings
// `crate::geometry` and `crate::zones`.
use lbm_geom as geometry;
use lbm_zones as zones;

use cursor::CursorEnv;
use event::MouseEventArg;

use crate::geometry::{Point, Rect, Segment, Side};
use crate::zones::zone_link::{at_physical_index, at_pixel_index};
use crate::zones::{Algorithm, ZoneId, ZonesLayout};

/// Which per-move handler is active (C++ `_onMouseMoveFunc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    ExtFirst,
    Straight,
    Cross,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FreelookReason {
    CursorHidden,
    ExternalClip,
}

/// Identity of a zone-border link, replacing the C++ `const ZoneLink*` pointer
/// used to detect "same border as last event" for resistance tracking.
///
/// `drag` is part of the identity on purpose: pressing a button mid-push changes
/// which of the link's two resistances applies, so the accumulator must re-arm
/// rather than keep draining a value that no longer governs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResistanceKey {
    zone: ZoneId,
    side: Side,
    index: usize,
    drag: bool,
}

pub struct MouseEngine {
    pub layout: ZonesLayout,

    old_point: Point<i32>,
    old_zone: Option<ZoneId>,
    /// Clip that was active before LBM first confined the cursor. Kept until
    /// LBM restores it or another application replaces our confinement.
    old_clip_rect: Rect<i32>,
    /// Last clip LBM applied. This is the ownership check that prevents a
    /// teardown/reload from restoring over a newer game-owned ClipCursor rect.
    managed_clip_rect: Rect<i32>,
    mode: Mode,

    current_resistance: Option<ResistanceKey>,
    border_resistance: f64,
    border_resistance_px: i64,

    was_freelook: bool,
    last_freelook_check: u64,
}

impl MouseEngine {
    pub fn new() -> Self {
        MouseEngine {
            layout: ZonesLayout::default(),
            old_point: Point::default(),
            old_zone: None,
            old_clip_rect: Rect::empty(),
            managed_clip_rect: Rect::empty(),
            mode: Mode::ExtFirst,
            current_resistance: None,
            border_resistance: 0.0,
            border_resistance_px: 0,
            was_freelook: false,
            last_freelook_check: 0,
        }
    }

    /// C++ `MouseEngine::Layout.Load`. Replacing the layout drops the old arena;
    /// `reset` then clears `old_zone` so no stale `ZoneId` is used before the next
    /// `ExtFirst` re-resolves it (the C++ left `_oldZone` dangling here).
    pub fn load(&mut self, layout: ZonesLayout) {
        self.layout = layout;
        self.reset();
    }

    /// C++ `MouseEngine::Reset`.
    fn reset(&mut self) {
        self.mode = Mode::ExtFirst;
        self.old_zone = None;
    }

    // --- clip save/restore ---------------------------------------------------

    fn save_clip(&mut self, env: &impl CursorEnv) {
        // A resisted border can apply the same confinement for many consecutive
        // events. Preserve the clip from before LBM's FIRST write; overwriting it
        // with our own zone rect would later restore a stale LBM confinement.
        if self.old_clip_rect.is_empty() {
            self.old_clip_rect = env.get_clip();
        }
    }

    fn set_managed_clip(&mut self, env: &mut impl CursorEnv, rect: Rect<i32>) {
        env.set_clip(rect);
        self.managed_clip_rect = rect;
    }

    fn owns_current_clip(&self, env: &impl CursorEnv) -> bool {
        !self.managed_clip_rect.is_empty() && env.get_clip() == self.managed_clip_rect
    }

    /// Restore only a confinement LBM still owns.
    ///
    /// `ClipCursor` is process-global. A game may replace our temporary zone
    /// clip before the next mouse event; in that case its new rect is ownership
    /// changing hands, not something LBM is allowed to overwrite or clear.
    pub fn restore_managed_clip(&mut self, env: &mut impl CursorEnv) {
        if !self.old_clip_rect.is_empty() && self.owns_current_clip(env) {
            env.set_clip(self.old_clip_rect);
        }
        self.old_clip_rect = Rect::empty();
        self.managed_clip_rect = Rect::empty();
    }

    /// Whether a clip set by LBM may still be active (the hook uses it to let go
    /// of an edge clip once the pointer has been still for a while).
    pub fn holds_clip(&self) -> bool {
        !self.managed_clip_rect.is_empty()
    }

    /// Touch owns an absolute desktop position, including during a temporary
    /// override. Drop mouse crossing history and release only our confinement
    /// before Windows applies that position.
    pub fn begin_touch(&mut self, env: &mut impl CursorEnv) {
        self.restore_managed_clip(env);
        self.reset();
    }

    /// Return from touch without treating the absolute jump as a monitor crossing.
    /// Release only our own temporary confinement before asking Windows to warp.
    pub fn resume_after_touch(
        &mut self,
        env: &mut impl CursorEnv,
        target: Point<i32>,
    ) -> Point<i32> {
        self.begin_touch(env);
        env.set_mouse_location(target);
        env.get_mouse_location()
    }

    // --- entry: freelook gate + dispatch (C++ MouseEngine::OnMouseMove) -------

    pub fn on_mouse_move<E: CursorEnv>(&mut self, env: &mut E, e: &mut MouseEventArg) {
        let check_freelook = if !self.layout.freelook_enabled {
            // detection switched off (#502): resume immediately if it had fired
            self.was_freelook = false;
            false
        } else if self.was_freelook {
            env.tick_count().wrapping_sub(self.last_freelook_check)
                >= self.layout.freelook_check_interval_ms as u64
        } else if self.mode == Mode::ExtFirst {
            true
        } else if let Some(old_zone) = self.old_zone {
            let bounds = self.layout.arena[old_zone].pixels_bounds();
            e.point.x() <= bounds.left()
                || e.point.x() >= bounds.right() - 1
                || e.point.y() <= bounds.top()
                || e.point.y() >= bounds.bottom() - 1
        } else {
            true
        };

        if check_freelook {
            self.last_freelook_check = env.tick_count();
            let reason = self.freelook_reason(env);
            let freelook = reason.is_some();
            if freelook != self.was_freelook {
                if freelook {
                    // Entering freelook: hand the game a clean cursor environment.
                    self.restore_managed_clip(env);
                    self.reset();
                    eprintln!(
                        "[LittleBigMouse.Hook] pointer-capture bypass entered: {:?}",
                        reason.unwrap()
                    );
                } else {
                    eprintln!("[LittleBigMouse.Hook] pointer-capture bypass left");
                }
                self.was_freelook = freelook;
            }
        }

        if self.was_freelook {
            e.handled = false;
        } else {
            match self.mode {
                Mode::ExtFirst => self.on_mouse_move_ext_first(env, e),
                Mode::Straight => self.on_mouse_move_straight(env, e),
                Mode::Cross => self.on_mouse_move_cross(env, e),
            }
        }
    }

    fn freelook_reason(&self, env: &impl CursorEnv) -> Option<FreelookReason> {
        if env.cursor_hidden() {
            return Some(FreelookReason::CursorHidden);
        }
        // Skip the clip check only while LBM's own rect is still active. If a
        // game replaced it, ownership changed and its confinement is freelook.
        if !self.owns_current_clip(env) && env.clip_is_subrect_of_virtual_screen() {
            return Some(FreelookReason::ExternalClip);
        }
        None
    }

    /// C++ `CheckForStopped`.
    ///
    /// Deviation from the C++: the clip is no longer released on every event,
    /// only on stop. Pushing against an edge with no neighbour sends an event
    /// outside the zone on every report, and each one used to release the clip
    /// here and set it again in `no_zone_matches`. On Windows, a report during
    /// which the hook calls `ClipCursor` loses its movement (measured, whatever
    /// the rect), so sliding along such an edge lost most of the horizontal
    /// motion. The clip is now held while the cursor stays on the zone's edge
    /// rows/columns (the hook still sees unclamped points, so crossings are
    /// still detected) and released when the cursor is back in the interior,
    /// before a crossing, on `ExtFirst`, on freelook entry, on touch and on stop.
    fn check_for_stopped(&mut self, env: &mut impl CursorEnv, e: &MouseEventArg) -> bool {
        if e.running {
            return false;
        }
        self.restore_managed_clip(env);
        self.mode = Mode::ExtFirst;
        true
    }

    // --- ExtFirst ------------------------------------------------------------

    fn on_mouse_move_ext_first(&mut self, env: &mut impl CursorEnv, e: &mut MouseEventArg) {
        if self.check_for_stopped(env, e) {
            return;
        }
        // A clip still held from before a layout reload belongs to the old layout.
        self.restore_managed_clip(env);
        self.old_point = e.point;
        self.old_zone = self.layout.containing_pixel(self.old_point);
        if self.old_zone.is_none() {
            return;
        }
        self.mode = match self.layout.algorithm {
            Algorithm::Strait => Mode::Straight,
            Algorithm::CornerCrossing => Mode::Cross,
        };
    }

    // --- Strait --------------------------------------------------------------

    fn on_mouse_move_straight(&mut self, env: &mut impl CursorEnv, e: &mut MouseEventArg) {
        if self.check_for_stopped(env, e) {
            return;
        }
        let p_in = e.point;
        let old_zone = self.old_zone.unwrap();
        let bounds = self.layout.arena[old_zone].pixels_bounds();

        // C++ order: right, left, bottom, top — first matching border wins.
        //
        // Deliberate deviation from the C++ (`dist >= 0`): a crossing fires only
        // once the candidate leaves the zone (`dist > 0`). The C++ threshold made
        // the zone's own edge columns (left(), right()-1) trigger at distance 0 —
        // but those columns are exactly where crossings LAND, so a landed cursor
        // re-crossed backwards on the next event even for a purely tangential
        // (vertical) move. Invisible between same-DPI monitors (the y remap is
        // near identity), a violent ping-pong between mismatched ones.
        let right_dist = 1 + p_in.x() - bounds.right();
        if right_dist > 0 {
            self.strait_cross(env, e, old_zone, Side::Right, p_in.y(), right_dist);
            return;
        }
        let left_dist = bounds.left() - p_in.x();
        if left_dist > 0 {
            self.strait_cross(env, e, old_zone, Side::Left, p_in.y(), left_dist);
            return;
        }
        let bottom_dist = 1 + p_in.y() - bounds.bottom();
        if bottom_dist > 0 {
            self.strait_cross(env, e, old_zone, Side::Bottom, p_in.x(), bottom_dist);
            return;
        }
        let top_dist = bounds.top() - p_in.y();
        if top_dist > 0 {
            self.strait_cross(env, e, old_zone, Side::Top, p_in.x(), top_dist);
            return;
        }

        // No border crossed: pass the event through. Re-arm the resistance only
        // once the cursor actually leaves the edge columns: while a resisted push
        // pins the cursor against the border, the tangential (y) frames land here
        // as plain interior moves — with the `dist > 0` thresholds above there are
        // no 0-distance "attempts" keeping the link alive anymore, so resetting
        // unconditionally would restart a half-drained resistance every pixel.
        // The clip follows the same rule (see `check_for_stopped`).
        if p_in.x() > bounds.left()
            && p_in.x() < bounds.right() - 1
            && p_in.y() > bounds.top()
            && p_in.y() < bounds.bottom() - 1
        {
            self.current_resistance = None;
            self.restore_managed_clip(env);
        }
        self.old_point = p_in;
        e.handled = false;
    }

    /// One Strait border crossing: resolve the link, apply resistance, and either
    /// move the cursor into the target zone or stick it to the border.
    fn strait_cross(
        &mut self,
        env: &mut impl CursorEnv,
        e: &mut MouseEventArg,
        zone: ZoneId,
        side: Side,
        coord: i32,
        dist: i32,
    ) {
        // Extract everything from the arena before we mutate resistance state.
        let bounds = self.layout.arena[zone].pixels_bounds();
        let links = self.side_links(zone, side);
        let Some(index) = at_pixel_index(links, coord) else {
            // No links on this side (malformed layout): can't cross here.
            self.no_zone_matches(env, e);
            return;
        };
        let link = &links[index];
        // A diagonal exit through a corner reaches the side with `coord` already
        // past its end, on a link that runs off the edge (#747): the compiler
        // gives those a target whenever the neighbour extends beyond the corner,
        // but no section can be drawn there, so their resistance is always 0. The
        // cursor still leaves through the edge's last pixel, and the section drawn
        // there governs — the same one a straight push into the corner meets, so
        // the two kinds of push also drain a single resistance.
        let (span_from, span_to) = match side {
            Side::Left | Side::Right => (bounds.top(), bounds.bottom() - 1),
            _ => (bounds.left(), bounds.right() - 1),
        };
        let gate = at_pixel_index(links, coord.clamp(span_from, span_to)).unwrap_or(index);
        let resistance_px = links[gate].border_resistance_px;

        // Resolve the target BEFORE mapping the coordinate: the catch-all no-target link carries
        // i32::MIN/MAX sentinel bounds, so mapping through it is both meaningless and (pre-fix) an
        // overflow. A `None` target means the cursor hit an edge with no neighbour → confine.
        let Some(target) = link.target else {
            self.no_zone_matches(env, e);
            return;
        };
        let to_target = link.to_target_pixel(coord);

        if !self.try_pass_border_pixel(env, zone, side, gate, resistance_px, dist) {
            self.no_zone_matches(env, e);
            return;
        }

        let tb = self.layout.arena[target].pixels_bounds();
        let p_out = match side {
            Side::Right => Point::new(tb.left(), to_target),
            Side::Left => Point::new(tb.right() - 1, to_target),
            Side::Bottom => Point::new(to_target, tb.top()),
            Side::Top => Point::new(to_target, tb.bottom() - 1),
            Side::None => unreachable!(),
        };
        self.move_cursor(env, e, p_out, target);
    }

    // --- Cross ---------------------------------------------------------------

    fn on_mouse_move_cross(&mut self, env: &mut impl CursorEnv, e: &mut MouseEventArg) {
        if self.check_for_stopped(env, e) {
            return;
        }
        let old_zone = self.old_zone.unwrap();

        let bounds = self.layout.arena[old_zone].pixels_bounds();
        if bounds.contains(e.point) {
            // Same guard as Straight (see on_mouse_move_straight): while a
            // resisted push pins the cursor against the border, tangential and
            // zero-dx frames land here on the edge columns — resetting there
            // re-armed a half-drained resistance every frame and turned any
            // resisted border into a wall ("adhesion" feel in Cross mode).
            // The clip follows the same rule (see `check_for_stopped`).
            if e.point.x() > bounds.left()
                && e.point.x() < bounds.right() - 1
                && e.point.y() > bounds.top()
                && e.point.y() < bounds.bottom() - 1
            {
                self.current_resistance = None;
                self.restore_managed_clip(env);
            }
            self.old_point = e.point;
            e.handled = false;
            return;
        }

        let p_in_mm_old = self.layout.arena[old_zone].to_physical(self.old_point);
        let p_in_mm = self.layout.arena[old_zone].to_physical(e.point);
        let trip = Segment::new(p_in_mm_old, p_in_mm);
        let min_dist_squared = self.layout.max_travel_distance_squared;

        let (zone_out, p_out_in_mm) = self.find_target_zone(Some(old_zone), trip, min_dist_squared);
        if let Some(zone_out) = zone_out {
            if self.try_pass_border_cross(env, old_zone, zone_out, trip, p_out_in_mm) {
                self.move_in_mm(env, e, p_out_in_mm, zone_out);
            } else {
                self.no_zone_matches(env, e);
            }
            return;
        }

        if self.layout.loop_x {
            let width = self.layout.width();
            let shift = if trip.b().x() < trip.a().x() {
                Some(Point::new(width, 0.0))
            } else if trip.b().x() > trip.a().x() {
                Some(Point::new(-width, 0.0))
            } else {
                None
            };
            if let Some(shift) = shift {
                let shifted = trip + shift;
                let (zone_out, p_out) = self.find_target_zone(None, shifted, min_dist_squared);
                if let Some(zone_out) = zone_out {
                    // The destination, brought back next to the zone it is left from.
                    let destination = p_out - shift;
                    if self.try_pass_border_cross(env, old_zone, zone_out, trip, destination) {
                        self.move_in_mm(env, e, p_out, zone_out);
                    } else {
                        self.no_zone_matches(env, e);
                    }
                    return;
                }
            }
        }

        if self.layout.loop_y {
            let height = self.layout.height();
            let shift = if trip.b().y() < trip.a().y() {
                Some(Point::new(0.0, height))
            } else if trip.b().y() > trip.a().y() {
                Some(Point::new(0.0, -height))
            } else {
                None
            };
            if let Some(shift) = shift {
                let shifted = trip + shift;
                let (zone_out, p_out) = self.find_target_zone(None, shifted, min_dist_squared);
                if let Some(zone_out) = zone_out {
                    // The destination, brought back next to the zone it is left from.
                    let destination = p_out - shift;
                    if self.try_pass_border_cross(env, old_zone, zone_out, trip, destination) {
                        self.move_in_mm(env, e, p_out, zone_out);
                    } else {
                        self.no_zone_matches(env, e);
                    }
                    return;
                }
            }
        }

        self.no_zone_matches(env, e);
    }

    /// C++ `FindTargetZone`: the zone whose border the mouse direction crosses at
    /// the shortest travel, plus the exit point (mm).
    fn find_target_zone(
        &self,
        current: Option<ZoneId>,
        trip: Segment<f64>,
        min_dist_squared: f64,
    ) -> (Option<ZoneId>, Point<f64>) {
        let mut zone_out: Option<ZoneId> = None;
        let mut p_out_in_mm = trip.b();
        let mut min_dist_squared = min_dist_squared;
        let trip_line = trip.line();

        for &zid in &self.layout.zones {
            if current == Some(zid) {
                continue;
            }
            let zone = &self.layout.arena[zid];

            if zone.contains_mm(trip.b()) {
                zone_out = Some(zid);
                min_dist_squared = 0.0;
                continue;
            }

            for p in zone.physical_inside().intersect(&trip_line) {
                // Reject intersections that lie against the direction of travel.
                if p.x() < trip.a().x() {
                    if trip.b().x() > trip.a().x() {
                        continue;
                    }
                } else if trip.b().x() < trip.a().x() {
                    continue;
                }
                if p.y() < trip.a().y() {
                    if trip.b().y() > trip.a().y() {
                        continue;
                    }
                } else if trip.b().y() < trip.a().y() {
                    continue;
                }

                let dx = p.x() - trip.b().x();
                let dy = p.y() - trip.b().y();
                let dist = dx * dx + dy * dy;

                if dist > min_dist_squared {
                    continue;
                }
                min_dist_squared = dist;
                zone_out = Some(zid);
                p_out_in_mm = p;
            }
        }

        (zone_out, p_out_in_mm)
    }

    /// C++ `TryPassBorderCross`, plus the corner rule of [`Self::corner_link`].
    fn try_pass_border_cross(
        &mut self,
        env: &mut impl CursorEnv,
        zone: ZoneId,
        zone_out: ZoneId,
        trip: Segment<f64>,
        destination: Point<f64>,
    ) -> bool {
        // Links name main zones; a loop clone is reached through its main's links.
        let zone_out = self.layout.arena[zone_out].main;
        let bounds = self.layout.arena[zone].physical_bounds();
        let mut p = Point::default();

        let borders = [
            (
                Side::Left,
                Segment::new(bounds.top_left(), bounds.bottom_left()),
                true,
            ),
            (
                Side::Right,
                Segment::new(bounds.top_right(), bounds.bottom_right()),
                true,
            ),
            (
                Side::Top,
                Segment::new(bounds.top_left(), bounds.top_right()),
                false,
            ),
            (
                Side::Bottom,
                Segment::new(bounds.bottom_left(), bounds.bottom_right()),
                false,
            ),
        ];

        for (side, border, use_y) in borders {
            if border.is_intersecting_segment(&trip, &mut p) {
                let distance = Segment::new(p, trip.b()).size();
                let pos = if use_y { p.y() } else { p.x() };
                let links = self.side_links(zone, side);
                let Some(index) = at_physical_index(links, pos) else {
                    return false;
                };
                // Cutting a corner goes past two sections: the crossed edge's,
                // and the adjacent edge's at the corner. The stricter one holds,
                // so the corner rule can add a resistance but never lift one.
                let (side, index) = match self.corner_link(zone, side, destination) {
                    Some(corner)
                        if links[index].target != Some(zone_out)
                            && self.stricter(env, zone, corner, (side, index)) =>
                    {
                        corner
                    }
                    _ => (side, index),
                };
                let resistance = self.side_links(zone, side)[index].border_resistance;
                return self.try_pass_border(env, zone, side, index, resistance, distance);
            }
        }
        false
    }

    /// Whether link `a` of `zone` resists more than link `b` in the current
    /// mode (moving or dragging).
    fn stricter(
        &self,
        env: &impl CursorEnv,
        zone: ZoneId,
        a: (Side, usize),
        b: (Side, usize),
    ) -> bool {
        let drag = env.buttons_down() as usize;
        let resistance = |(side, index): (Side, usize)| {
            self.side_links(zone, side)[index].border_resistance[drag]
        };
        resistance(a) > resistance(b)
    }

    /// The adjacent edge's link at the corner, for a trip that cuts it (#747):
    /// it left `zone` through `crossed`, whose link there does not lead where
    /// the cursor goes, and its `destination` — where Cross resolved it, which
    /// may lie well past the received point — is beyond the adjacent side: a
    /// flick over the corner into a neighbour that extends beyond it. The
    /// section drawn on that side at the corner is the one a straight push into
    /// the corner meets, and it must hold this trip too.
    fn corner_link(&self, zone: ZoneId, crossed: Side, end: Point<f64>) -> Option<(Side, usize)> {
        let bounds = self.layout.arena[zone].physical_bounds();
        // The adjacent side `end` lies beyond, and the corner's position along
        // it: its start or its end, whichever touches the crossed side.
        let (adjacent, corner, at_end) = match crossed {
            Side::Top | Side::Bottom => {
                let corner = if crossed == Side::Top {
                    bounds.top()
                } else {
                    bounds.bottom()
                };
                let at_end = crossed == Side::Bottom;
                if end.x() > bounds.right() {
                    (Side::Right, corner, at_end)
                } else if end.x() < bounds.left() {
                    (Side::Left, corner, at_end)
                } else {
                    return None;
                }
            }
            Side::Left | Side::Right => {
                let corner = if crossed == Side::Left {
                    bounds.left()
                } else {
                    bounds.right()
                };
                let at_end = crossed == Side::Right;
                if end.y() < bounds.top() {
                    (Side::Top, corner, at_end)
                } else if end.y() > bounds.bottom() {
                    (Side::Bottom, corner, at_end)
                } else {
                    return None;
                }
            }
            Side::None => return None,
        };
        let links = self.side_links(zone, adjacent);
        // Links are half-open `[from, to)`: the start of the side is found as
        // is, but its end belongs to the link *before* the one starting there,
        // which is the off-edge one this must not pick.
        let index = if at_end {
            links.iter().position(|l| corner <= l.to)
        } else {
            at_physical_index(links, corner)
        }?;
        Some((adjacent, index))
    }

    // --- resistance (C++ TryPassBorder / TryPassBorderPixel) -----------------

    fn try_pass_border(
        &mut self,
        env: &impl CursorEnv,
        zone: ZoneId,
        side: Side,
        index: usize,
        link_resistance: [f64; 2],
        distance: f64,
    ) -> bool {
        if env.ctrl_down() {
            return true;
        }
        let drag = env.buttons_down();
        let key = ResistanceKey {
            zone,
            side,
            index,
            drag,
        };
        if self.current_resistance != Some(key) {
            self.current_resistance = Some(key);
            self.border_resistance = link_resistance[drag as usize];
        }
        // A blocked border carries INFINITY here, which no subtraction brings
        // down to zero — the wall falls out of the arithmetic, not a branch.
        self.border_resistance -= distance;
        self.border_resistance <= 0.0
    }

    fn try_pass_border_pixel(
        &mut self,
        env: &impl CursorEnv,
        zone: ZoneId,
        side: Side,
        index: usize,
        link_resistance_px: [i64; 2],
        distance: i32,
    ) -> bool {
        if env.ctrl_down() {
            return true;
        }
        let drag = env.buttons_down();
        let key = ResistanceKey {
            zone,
            side,
            index,
            drag,
        };
        if self.current_resistance != Some(key) {
            self.current_resistance = Some(key);
            self.border_resistance_px = link_resistance_px[drag as usize];
        }
        // Blocked borders start at i64::MAX: draining it at a realistic pixel
        // rate would take longer than the machine will ever run.
        self.border_resistance_px -= distance as i64;
        self.border_resistance_px <= 0
    }

    // --- moves ---------------------------------------------------------------

    fn move_in_mm(
        &mut self,
        env: &mut impl CursorEnv,
        e: &mut MouseEventArg,
        p_out_in_mm: Point<f64>,
        zone_out: ZoneId,
    ) {
        let p_out = self.layout.arena[zone_out].to_pixels(p_out_in_mm);
        self.move_cursor(env, e, p_out, zone_out);
    }

    /// C++ `Move`.
    fn move_cursor(
        &mut self,
        env: &mut impl CursorEnv,
        e: &mut MouseEventArg,
        p_out: Point<i32>,
        zone_out: ZoneId,
    ) {
        let old_zone = self.old_zone.unwrap();
        let travel = self.layout.travel_pixels(old_zone, zone_out);

        // Keep the zone actually entered (matters for duplicated displays #83/#222).
        self.old_zone = Some(zone_out);
        self.old_point = p_out;

        let r = self.layout.arena[zone_out].pixels_bounds();

        // Release the edge clip held by `no_zone_matches`; if another app has
        // replaced it meanwhile, drop our saved clip so its rect is saved instead.
        self.restore_managed_clip(env);
        self.save_clip(env);
        let mut pos = e.point;
        for rect in &travel {
            if rect.contains(pos) {
                continue;
            }
            self.set_managed_clip(env, *rect);
            pos = env.get_mouse_location();
            if rect.contains(p_out) {
                break;
            }
        }

        self.set_managed_clip(env, r);
        env.set_mouse_location(p_out);
        e.handled = true;
    }

    /// C++ `NoZoneMatches` — clip the cursor back into the current zone.
    fn no_zone_matches(&mut self, env: &mut impl CursorEnv, e: &mut MouseEventArg) {
        let bounds = self.layout.arena[self.old_zone.unwrap()].pixels_bounds();
        // Already confined to this zone by an earlier push: keep that clip
        // instead of calling ClipCursor again on every report.
        if self.managed_clip_rect != bounds || !self.owns_current_clip(env) {
            // Drop a saved clip that another app has replaced since, so the
            // rect restored later is that app's, not the one before it.
            self.restore_managed_clip(env);
            self.save_clip(env);
            self.set_managed_clip(env, bounds);
        }
        e.handled = false;
    }

    fn side_links(&self, zone: ZoneId, side: Side) -> &[crate::zones::ZoneLink] {
        let z = &self.layout.arena[zone];
        match side {
            Side::Left => &z.left,
            Side::Top => &z.top,
            Side::Right => &z.right,
            Side::Bottom => &z.bottom,
            Side::None => &[],
        }
    }
}

impl Default for MouseEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeCursor {
        pos: Point<i32>,
        clip: Rect<i32>,
        ctrl: bool,
        buttons: bool,
        hidden: bool,
        clipped_sub: bool,
        tick: u64,
        set_clip_calls: u32,
    }

    impl FakeCursor {
        fn new() -> Self {
            FakeCursor {
                pos: Point::new(0, 0),
                // A realistic "whole virtual desktop" clip so save/restore behaves.
                clip: Rect::new(-10000, -10000, 30000, 20000),
                ctrl: false,
                buttons: false,
                hidden: false,
                clipped_sub: false,
                tick: 0,
                set_clip_calls: 0,
            }
        }
    }

    impl CursorEnv for FakeCursor {
        fn get_mouse_location(&self) -> Point<i32> {
            self.pos
        }
        fn set_mouse_location(&mut self, location: Point<i32>) {
            self.pos = location;
        }
        fn get_clip(&self) -> Rect<i32> {
            self.clip
        }
        fn set_clip(&mut self, r: Rect<i32>) {
            self.clip = r;
            self.set_clip_calls += 1;
        }
        fn ctrl_down(&self) -> bool {
            self.ctrl
        }
        fn buttons_down(&self) -> bool {
            self.buttons
        }
        fn cursor_hidden(&self) -> bool {
            self.hidden
        }
        fn clip_is_subrect_of_virtual_screen(&self) -> bool {
            self.clipped_sub
        }
        fn tick_count(&self) -> u64 {
            self.tick
        }
    }

    // "Left" (pixels -3840..0) is adjacent to "Right" (pixels 0..3840). Left's
    // RightLinks map its right edge onto Right (id 1) and Right's LeftLinks map
    // back onto Left (id 0), like a real layout. Strait algorithm.
    const FIXTURE: &str = concat!(
        r#"<ZonesLayout Priority="Normal" PriorityUnhooked="Below" Algorithm="Strait" MaxTravelDistance="200"><MainZones>"#,
        r#"<Zone Id="0" Name="Left"><PixelsBounds><Rect Left="-3840" Top="0" Width="3840" Height="2160"></Rect></PixelsBounds><PhysicalBounds><Rect Left="-567" Top="30.920075223319227" Width="527" Height="296"></Rect></PhysicalBounds>"#,
        r#"<RightLinks><ZoneLink From="0" To="393" SourceFromPixel="-225" SourceToPixel="2642" TargetFromPixel="0" TargetToPixel="2160" BorderResistance="0" TargetId="1"></ZoneLink>"#,
        r#"<ZoneLink From="393" To="1.7976931348623157E+308" SourceFromPixel="2642" SourceToPixel="2147483647" TargetFromPixel="-2147483648" TargetToPixel="2147483647" BorderResistance="0" TargetId="-1"></ZoneLink></RightLinks></Zone>"#,
        r#"<Zone Id="1" Name="Right"><PixelsBounds><Rect Left="0" Top="0" Width="3840" Height="2160"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="698" Height="393"></Rect></PhysicalBounds>"#,
        r#"<LeftLinks><ZoneLink From="0" To="393" SourceFromPixel="0" SourceToPixel="2160" TargetFromPixel="-225" TargetToPixel="2642" BorderResistance="0" TargetId="0"></ZoneLink></LeftLinks></Zone>"#,
        r#"</MainZones></ZonesLayout>"#,
    );

    fn engine() -> MouseEngine {
        let mut e = MouseEngine::new();
        e.load(ZonesLayout::from_xml(FIXTURE).unwrap());
        e
    }

    fn feed(eng: &mut MouseEngine, env: &mut FakeCursor, x: i32, y: i32) -> MouseEventArg {
        let mut ev = MouseEventArg::new(Point::new(x, y));
        eng.on_mouse_move(env, &mut ev);
        ev
    }

    #[test]
    fn first_event_initializes_tracking_without_moving() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let ev = feed(&mut eng, &mut env, -100, 1000);
        assert!(!ev.handled);
        assert_eq!(
            eng.old_zone,
            eng.layout.containing_pixel(Point::new(-100, 1000))
        );
    }

    #[test]
    fn interior_move_passes_through() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000); // init in Left
        let ev = feed(&mut eng, &mut env, -200, 1000); // still interior
        assert!(!ev.handled);
        assert_eq!(env.pos, Point::new(0, 0)); // cursor untouched
    }

    #[test]
    fn crossing_right_border_repositions_into_target_zone() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000); // init in Left
                                              // Move to Left's right edge (x=0): crosses into Right, y remapped by DPI.
        let ev = feed(&mut eng, &mut env, 0, 1000);
        assert!(ev.handled, "crossing must be handled");
        // to_target_pixel(1000) = (1000-(-225))*2160/(2642+225) = 922
        assert_eq!(env.pos, Point::new(0, 922));
        // Tracking followed the cursor into Right.
        let right = *eng
            .layout
            .zones
            .iter()
            .find(|&&z| eng.layout.arena[z].name == "Right")
            .unwrap();
        assert_eq!(eng.old_zone, Some(right));
    }

    #[test]
    fn ctrl_bypasses_border_resistance() {
        // Give the border some resistance and confirm Ctrl punches straight through.
        let xml = FIXTURE.replace(
            r#"BorderResistance="0" TargetId="1""#,
            r#"BorderResistance="500" TargetId="1""#,
        );
        let mut eng = MouseEngine::new();
        eng.load(ZonesLayout::from_xml(&xml).unwrap());
        let mut env = FakeCursor::new();
        env.ctrl = true;
        feed(&mut eng, &mut env, -100, 1000);
        let ev = feed(&mut eng, &mut env, 0, 1000);
        assert!(
            ev.handled,
            "Ctrl should force the crossing despite resistance"
        );
        assert_eq!(env.pos, Point::new(0, 922));
    }

    /// Rewrites the Left->Right link of [`FIXTURE`] with the given attributes.
    fn engine_with_link_attrs(attrs: &str) -> MouseEngine {
        let xml = FIXTURE.replace(
            r#"BorderResistance="0" TargetId="1""#,
            &format!(r#"{attrs} TargetId="1""#),
        );
        let mut eng = MouseEngine::new();
        eng.load(ZonesLayout::from_xml(&xml).unwrap());
        eng
    }

    #[test]
    fn drag_resistance_applies_only_when_a_button_is_down() {
        // The #389 setting: free while merely travelling, resisting while
        // dragging a window or rubber-banding a selection.
        let attrs = r#"BorderResistance="0" DragResistance="500""#;

        let mut eng = engine_with_link_attrs(attrs);
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000);
        assert!(
            feed(&mut eng, &mut env, 0, 1000).handled,
            "no button held: the border must be free"
        );

        let mut eng = engine_with_link_attrs(attrs);
        let mut env = FakeCursor::new();
        env.buttons = true;
        feed(&mut eng, &mut env, -100, 1000);
        assert!(
            !feed(&mut eng, &mut env, 0, 1000).handled,
            "button held: the drag resistance must hold the cursor back"
        );
    }

    #[test]
    fn move_resistance_applies_only_when_no_button_is_down() {
        // Mirror of the above: proves the two resistances are not swapped.
        let attrs = r#"BorderResistance="500" DragResistance="0""#;

        let mut eng = engine_with_link_attrs(attrs);
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000);
        assert!(!feed(&mut eng, &mut env, 0, 1000).handled);

        let mut eng = engine_with_link_attrs(attrs);
        let mut env = FakeCursor::new();
        env.buttons = true;
        feed(&mut eng, &mut env, -100, 1000);
        assert!(feed(&mut eng, &mut env, 0, 1000).handled);
    }

    #[test]
    fn blocked_border_never_yields() {
        let mut eng = engine_with_link_attrs(r#"BorderResistance="0" MoveBlock="True""#);
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000);
        for i in 0..10_000 {
            assert!(
                !feed(&mut eng, &mut env, 0, 1000).handled,
                "a blocked border must not drain (gave way on push {i})"
            );
        }
    }

    #[test]
    fn ctrl_bypasses_a_blocked_border() {
        // The escape hatch: however a layout is configured, Ctrl always gets the
        // user out. Without it, blocking a whole shared edge would be a trap.
        let mut eng = engine_with_link_attrs(r#"BorderResistance="0" MoveBlock="True""#);
        let mut env = FakeCursor::new();
        env.ctrl = true;
        feed(&mut eng, &mut env, -100, 1000);
        assert!(feed(&mut eng, &mut env, 0, 1000).handled);
        assert_eq!(env.pos, Point::new(0, 922));
    }

    #[test]
    fn pressing_a_button_mid_push_rearms_resistance() {
        // 1 mm over this link is 7 px of resistance, and each push drains 1 px,
        // so the 7th push would cross. Pressing a button on the 7th switches the
        // link's mode: the accumulator must reload from the drag value (blocked)
        // instead of finishing the move drain it had almost completed.
        let mut eng = engine_with_link_attrs(r#"BorderResistance="1" DragBlock="True""#);
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000);
        for _ in 0..6 {
            assert!(!feed(&mut eng, &mut env, 0, 1000).handled);
        }

        env.buttons = true;
        for i in 0..100 {
            assert!(
                !feed(&mut eng, &mut env, 0, 1000).handled,
                "pressing a button must re-arm, not inherit the drained move counter (push {i})"
            );
        }
    }

    #[test]
    fn landing_column_is_stable_under_tangential_motion() {
        // Cross Left -> Right (lands on Right's first column, x=0), then move
        // purely vertically: the pre-fix `dist >= 0` threshold fired Right's
        // LeftLinks at distance 0 and ping-ponged the cursor straight back.
        let mut eng = engine();
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000); // init in Left
        let ev = feed(&mut eng, &mut env, 0, 1000); // cross, land at (0, 922)
        assert!(ev.handled);
        assert_eq!(env.pos, Point::new(0, 922));

        let ev = feed(&mut eng, &mut env, 0, 921); // tangential move on the edge column
        assert!(
            !ev.handled,
            "vertical move on the landing column must not re-cross"
        );
        assert_eq!(env.pos, Point::new(0, 922), "cursor must not be warped");

        let ev = feed(&mut eng, &mut env, -1, 921); // actually leaving: crosses back
        assert!(ev.handled, "moving past the edge must still cross");
        assert_eq!(env.pos.x(), -1, "landed on Left's last column");
    }

    #[test]
    fn resistance_survives_tangential_frames_while_pinned() {
        // Right's LeftLink gets a resistance of 2mm over 393mm/2160px -> 10px.
        // While pinned against the border, pushes (dist=1) interleave with
        // tangential y frames on the edge column; those frames must not re-arm
        // the resistance or the border becomes impassable diagonally.
        let xml = FIXTURE.replace(
            r#"SourceFromPixel="0" SourceToPixel="2160" TargetFromPixel="-225" TargetToPixel="2642" BorderResistance="0""#,
            r#"SourceFromPixel="0" SourceToPixel="2160" TargetFromPixel="-225" TargetToPixel="2642" BorderResistance="2""#,
        );
        let mut eng = MouseEngine::new();
        eng.load(ZonesLayout::from_xml(&xml).unwrap());
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, 100, 1000); // init in Right

        let mut crossed_at = None;
        for i in 0..20 {
            let ev = feed(&mut eng, &mut env, -1, 1000 - i); // push (dist=1)
            if ev.handled {
                crossed_at = Some(i);
                break;
            }
            // Tangential frame on the pinned column: must not reset the drain.
            let ev = feed(&mut eng, &mut env, 0, 1000 - i - 1);
            assert!(!ev.handled);
        }
        assert_eq!(
            crossed_at,
            Some(9),
            "10px of resistance -> pass on the 10th push"
        );
    }

    #[test]
    fn cross_mode_resistance_survives_tangential_frames_while_pinned() {
        // Cross-mode twin of resistance_survives_tangential_frames_while_pinned:
        // the interior fast-path used to reset the drain on EVERY contained
        // frame — the pinned edge column is contained, so tangential/zero-dx
        // frames re-armed the resistance and a resisted border became a wall.
        let xml = FIXTURE
            .replace(r#"Algorithm="Strait""#, r#"Algorithm="Cross""#)
            .replace(
                r#"SourceFromPixel="0" SourceToPixel="2160" TargetFromPixel="-225" TargetToPixel="2642" BorderResistance="0""#,
                r#"SourceFromPixel="0" SourceToPixel="2160" TargetFromPixel="-225" TargetToPixel="2642" BorderResistance="3""#,
            );
        let mut eng = MouseEngine::new();
        eng.load(ZonesLayout::from_xml(&xml).unwrap());
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, 100, 1000); // init in Right

        // Right is 698mm/3840px: a 1px overshoot drains ~0.09mm per push, so
        // 3mm of resistance passes after a few dozen pushes — but only if the
        // interleaved tangential frames don't reset the drain.
        let mut crossed = None;
        for i in 0..100 {
            let ev = feed(&mut eng, &mut env, -1, 1000 - i); // push 1px past the border
            if ev.handled {
                crossed = Some(i);
                break;
            }
            let ev = feed(&mut eng, &mut env, 0, 1000 - i - 1); // tangential, contained
            assert!(!ev.handled);
        }
        assert!(
            crossed.is_some(),
            "the drain must survive tangential frames and eventually pass"
        );
        assert!(
            crossed.unwrap() > 0,
            "resistance must actually resist the first push"
        );
    }

    #[test]
    fn sliding_along_an_outer_edge_sets_the_clip_once() {
        // Left's top edge has no neighbour. Moving left while pushing up sends
        // every report above the zone; each one used to release the clip and
        // set it again (two ClipCursor calls per report), which slowed the
        // pointer down along the edge.
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let original = env.clip;
        let left = Rect::new(-3840, 0, 3840, 2160);
        feed(&mut eng, &mut env, -2000, 10); // init in Left

        // A real slide interleaves outward reports with tangential ones that
        // stay on the edge row (dy = 0): those must not release the clip either.
        for i in 1..=50 {
            let ev = feed(&mut eng, &mut env, -2000 - 2 * i, -1);
            assert!(!ev.handled, "an edge with no neighbour never warps");
            let ev = feed(&mut eng, &mut env, -2001 - 2 * i, 0);
            assert!(!ev.handled);
        }
        assert_eq!(env.clip, left, "confined to the zone while pushing");
        assert_eq!(env.set_clip_calls, 1, "one ClipCursor for the whole slide");

        // Leaving the edge releases the confinement.
        feed(&mut eng, &mut env, -2200, 100);
        assert_eq!(env.clip, original);
    }

    #[test]
    fn crossing_still_works_right_after_an_outer_edge_push() {
        // Pinned against Left's top edge, then straight into Right: the held
        // clip must not stop the crossing, and the clip from before LBM must
        // still be the one restored afterwards.
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let original = env.clip;
        feed(&mut eng, &mut env, -10, 10); // init in Left, near the right edge
        feed(&mut eng, &mut env, -5, -1); // push up: confined to Left
        feed(&mut eng, &mut env, -3, 0); // slide along the top row, clip kept
        feed(&mut eng, &mut env, -2, -1);

        // Still on the top row: the hook sees the unclamped point past the
        // right edge even while the clip holds (measured on Windows).
        let ev = feed(&mut eng, &mut env, 0, 0);
        assert!(ev.handled, "the crossing into Right must still happen");
        assert_eq!(env.pos.x(), 0, "landed on Right's first column");
        assert_eq!(env.clip, Rect::new(0, 0, 3840, 2160));

        feed(&mut eng, &mut env, 100, 100); // interior move in Right
        assert_eq!(env.clip, original, "the pre-LBM clip is restored");
    }

    fn cross_engine() -> MouseEngine {
        let mut eng = MouseEngine::new();
        eng.load(
            ZonesLayout::from_xml(
                &FIXTURE.replace(r#"Algorithm="Strait""#, r#"Algorithm="Cross""#),
            )
            .unwrap(),
        );
        eng
    }

    #[test]
    fn cross_sliding_along_an_outer_edge_sets_the_clip_once() {
        // Cross twin of sliding_along_an_outer_edge_sets_the_clip_once.
        let mut eng = cross_engine();
        let mut env = FakeCursor::new();
        let original = env.clip;
        feed(&mut eng, &mut env, -2000, 10); // init in Left

        for i in 1..=50 {
            let ev = feed(&mut eng, &mut env, -2000 - 2 * i, -1);
            assert!(!ev.handled, "an edge with no neighbour never warps");
            let ev = feed(&mut eng, &mut env, -2001 - 2 * i, 0);
            assert!(!ev.handled);
        }
        assert_eq!(env.clip, Rect::new(-3840, 0, 3840, 2160));
        assert_eq!(env.set_clip_calls, 1, "one ClipCursor for the whole slide");

        feed(&mut eng, &mut env, -2200, 100);
        assert_eq!(env.clip, original);
    }

    #[test]
    fn cross_crossing_still_works_right_after_an_outer_edge_push() {
        let mut eng = cross_engine();
        let mut env = FakeCursor::new();
        let original = env.clip;
        feed(&mut eng, &mut env, -10, 10);
        feed(&mut eng, &mut env, -5, -1); // confined to Left
        feed(&mut eng, &mut env, -3, 0);

        let ev = feed(&mut eng, &mut env, 0, 0);
        assert!(ev.handled, "the crossing into Right must still happen");
        assert_eq!(env.pos.x(), 0);
        assert_eq!(env.clip, Rect::new(0, 0, 3840, 2160));

        feed(&mut eng, &mut env, 100, 100);
        assert_eq!(env.clip, original);
    }

    #[test]
    fn a_clip_replaced_while_held_is_the_one_restored_after_another_push() {
        // A game takes the clip while LBM holds its edge clip (freelook not
        // triggered). The next push confines again; leaving the edge must give
        // the game its rect back, not the clip from before LBM's first push.
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let game = Rect::new(-3000, 0, 500, 500);
        feed(&mut eng, &mut env, -2000, 10);
        feed(&mut eng, &mut env, -2001, -1); // LBM confines to Left
        env.clip = game;
        feed(&mut eng, &mut env, -2002, -1); // pushed again: LBM confines again
        assert_eq!(env.clip, Rect::new(-3840, 0, 3840, 2160));

        feed(&mut eng, &mut env, -2100, 100);
        assert_eq!(env.clip, game);
    }

    #[test]
    fn a_clip_replaced_while_held_is_the_one_restored_after_a_crossing() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let game = Rect::new(-3000, 0, 500, 500);
        feed(&mut eng, &mut env, -10, 10);
        feed(&mut eng, &mut env, -5, -1); // LBM confines to Left
        env.clip = game;
        assert!(feed(&mut eng, &mut env, 0, 5).handled); // into Right

        feed(&mut eng, &mut env, 100, 100);
        assert_eq!(env.clip, game);
    }

    #[test]
    fn a_layout_reload_releases_a_held_edge_clip() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let original = env.clip;
        feed(&mut eng, &mut env, -2000, 10);
        feed(&mut eng, &mut env, -2001, -1); // LBM confines to Left
        eng.load(ZonesLayout::from_xml(FIXTURE).unwrap());

        feed(&mut eng, &mut env, -2002, 0); // first event after the reload, on the edge row
        assert_eq!(env.clip, original);
    }

    #[test]
    fn freelook_when_cursor_hidden_passes_through() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000); // init
        env.hidden = true;
        env.tick = 1000;
        // At the border (would normally cross), but freelook is active.
        let ev = feed(&mut eng, &mut env, 0, 1000);
        assert!(!ev.handled, "freelook must pass the event through");
        assert_eq!(env.pos, Point::new(0, 0), "cursor untouched in freelook");
    }

    #[test]
    fn repeated_lbm_confinement_restores_the_original_clip() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let original = env.clip;
        let first_lbm_clip = Rect::new(-3840, 0, 3840, 2160);
        let second_lbm_clip = Rect::new(0, 0, 3840, 2160);

        eng.save_clip(&env);
        eng.set_managed_clip(&mut env, first_lbm_clip);
        // A second resisted/crossing frame must not replace `original` with
        // the first LBM rect.
        eng.save_clip(&env);
        eng.set_managed_clip(&mut env, second_lbm_clip);
        eng.restore_managed_clip(&mut env);

        assert_eq!(env.clip, original);
        assert!(eng.old_clip_rect.is_empty());
        assert!(eng.managed_clip_rect.is_empty());
    }

    #[test]
    fn game_clip_that_replaces_lbm_clip_survives_restore() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        let lbm_clip = Rect::new(-3840, 0, 3840, 2160);
        let game_clip = Rect::new(700, 300, 1920, 1080);

        eng.save_clip(&env);
        eng.set_managed_clip(&mut env, lbm_clip);
        // Another process calls ClipCursor after LBM. Its differing rect proves
        // that LBM no longer owns the global confinement.
        env.clip = game_clip;
        eng.restore_managed_clip(&mut env);

        assert_eq!(
            env.clip, game_clip,
            "LBM must not overwrite a newer game clip"
        );
        assert!(eng.old_clip_rect.is_empty());
        assert!(eng.managed_clip_rect.is_empty());
    }

    #[test]
    fn game_clip_replacing_lbm_clip_is_detected_as_freelook() {
        let mut eng = engine();
        let mut env = FakeCursor::new();

        eng.save_clip(&env);
        eng.set_managed_clip(&mut env, Rect::new(-3840, 0, 3840, 2160));
        env.clip = Rect::new(700, 300, 1920, 1080);
        env.clipped_sub = true;

        assert_eq!(
            eng.freelook_reason(&env),
            Some(FreelookReason::ExternalClip)
        );
    }

    #[test]
    fn reload_layout_does_not_use_stale_zone() {
        let mut eng = engine();
        let mut env = FakeCursor::new();
        feed(&mut eng, &mut env, -100, 1000); // old_zone points into the first arena
                                              // Reload: the old arena is dropped; old_zone must not be dereferenced.
        eng.load(ZonesLayout::from_xml(FIXTURE).unwrap());
        assert_eq!(eng.old_zone, None);
        // A fresh event re-initializes cleanly (no panic on a stale ZoneId).
        let ev = feed(&mut eng, &mut env, -100, 1000);
        assert!(!ev.handled);
        assert!(eng.old_zone.is_some());
    }

    #[test]
    fn hot_reload_under_motion_never_panics() {
        // The torture test: reload the layout repeatedly while feeding moves that
        // wander across the Left/Right border. If a stale ZoneId were ever
        // dereferenced, `arena[stale]` would panic — reaching the end proves the
        // generational arena makes the C++ use-after-free unrepresentable.
        let mut eng = engine();
        let mut env = FakeCursor::new();
        for i in 0..3000i32 {
            let x = -150 + (i.wrapping_mul(37) % 300);
            let y = 200 + (i % 1600);
            feed(&mut eng, &mut env, x, y);
            if i % 11 == 0 {
                eng.load(ZonesLayout::from_xml(FIXTURE).unwrap());
            }
        }
    }
}
