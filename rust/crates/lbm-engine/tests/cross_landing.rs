//! Cross mode: where a crossing lands must follow the move the user made.

use lbm_engine::cursor::CursorEnv;
use lbm_engine::event::MouseEventArg;
use lbm_engine::MouseEngine;
use lbm_geom::{Point, Rect};
use lbm_layout::geo::Rect as LR;
use lbm_layout::model::BorderResistance;
use lbm_layout::zoning::{Zone, ZonesLayout as Compiled};
use lbm_zones::ZonesLayout;

struct Cursor {
    pos: Point<i32>,
    clip: Rect<i32>,
}
impl CursorEnv for Cursor {
    fn get_mouse_location(&self) -> Point<i32> {
        self.pos
    }
    fn set_mouse_location(&mut self, l: Point<i32>) {
        self.pos = l;
    }
    fn get_clip(&self) -> Rect<i32> {
        self.clip
    }
    fn set_clip(&mut self, r: Rect<i32>) {
        self.clip = r;
    }
    fn ctrl_down(&self) -> bool {
        false
    }
    fn buttons_down(&self) -> bool {
        false
    }
    fn cursor_hidden(&self) -> bool {
        false
    }
    fn clip_is_subrect_of_virtual_screen(&self) -> bool {
        false
    }
    fn tick_count(&self) -> u64 {
        0
    }
}

/// Name, pixel bounds, physical bounds in mm.
type Z = (&'static str, (f64, f64, f64, f64), (f64, f64, f64, f64));

fn build(zs: &[Z]) -> MouseEngine {
    let mut l = Compiled {
        algorithm: "Cross".to_owned(),
        ..Compiled::default()
    };
    for (n, p, m) in zs {
        let z = Zone::new(
            l.zones.len(),
            BorderResistance::default(),
            Some(n.to_string()),
            Some(n.to_string()),
            LR::new(p.0, p.1, p.2, p.3),
            LR::new(m.0, m.1, m.2, m.3),
            None,
        );
        l.zones.push(z);
    }
    l.init();
    let mut e = MouseEngine::new();
    e.load(ZonesLayout::from_xml(&l.serialize()).unwrap());
    e
}

/// Move from one point to another and return where the engine puts the cursor.
fn go(e: &mut MouseEngine, from: (i32, i32), to: (i32, i32)) -> (i32, i32) {
    let mut c = Cursor {
        pos: Point::new(from.0, from.1),
        clip: Rect::new(-20000, -20000, 60000, 40000),
    };
    e.on_mouse_move(&mut c, &mut MouseEventArg::new(Point::new(from.0, from.1)));
    e.on_mouse_move(&mut c, &mut MouseEventArg::new(Point::new(to.0, to.1)));
    (c.pos.x(), c.pos.y())
}

const P: (f64, f64) = (527.0, 296.4);

/// A and C side by side, B on top of C: a move that ends inside C lands where it
/// ends, whatever the order the zones are listed in.
#[test]
fn landing_point_does_not_depend_on_zone_order() {
    let a: Z = ("A", (0., 0., 1920., 1080.), (0., 0., P.0, P.1));
    let b: Z = ("B", (1920., -1080., 1920., 1080.), (P.0, -P.1, P.0, P.1));
    let c: Z = ("C", (1920., 0., 1920., 1080.), (P.0, 0., P.0, P.1));
    for zones in [[a, b, c], [a, c, b]] {
        let mut engine = build(&zones);
        assert_eq!(go(&mut engine, (1900, 440), (1960, 400)), (1960, 400));
    }
}
