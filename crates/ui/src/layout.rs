//! Pane layout of one agent view: a split tree of panes, focus, zoom and resize. Pure, no GUI code.

use serde_json::{json, Value};

/// What a pane shows. A layout holds each pane at most once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pane {
    /// The terminal of an agent or shell, by agent ID.
    Term(String),
    Chat,
    Diff,
    Browser,
}

/// `Row` puts the two halves side by side, `Col` stacks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Row,
    Col,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Where a dragged tab lands on a pane: an edge splits, the centre replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Leaf(Pane),
    Split {
        axis: Axis,
        /// Share of the first half, kept in `MIN_RATIO..=1 - MIN_RATIO`.
        ratio: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub root: Node,
    pub focus: Pane,
    /// Only the focused pane shows.
    pub zoom: bool,
}

pub const MIN_RATIO: f32 = 0.1;
/// Width of the divider between two halves, in pixels.
pub const GAP: f32 = 6.;
/// Bad input never nests deeper than this.
const MAX_DEPTH: usize = 32;

fn clamp(r: f32) -> f32 {
    if r.is_finite() {
        r.clamp(MIN_RATIO, 1. - MIN_RATIO)
    } else {
        0.5
    }
}

fn split(axis: Axis, a: Node, b: Node) -> Node {
    Node::Split {
        axis,
        ratio: 0.5,
        a: Box::new(a),
        b: Box::new(b),
    }
}

fn leaves<'a>(n: &'a Node, out: &mut Vec<&'a Pane>) {
    match n {
        Node::Leaf(p) => out.push(p),
        Node::Split { a, b, .. } => {
            leaves(a, out);
            leaves(b, out);
        }
    }
}

/// The tree without pane `p`. `None` when nothing is left.
fn remove(n: Node, p: &Pane) -> Option<Node> {
    match n {
        Node::Leaf(q) if &q == p => None,
        Node::Split { axis, ratio, a, b } => match (remove(*a, p), remove(*b, p)) {
            (Some(a), Some(b)) => Some(Node::Split {
                axis,
                ratio,
                a: Box::new(a),
                b: Box::new(b),
            }),
            (one, other) => one.or(other),
        },
        leaf => Some(leaf),
    }
}

/// Path from `n` to pane `p`: `false` goes to the first half.
fn path_to(n: &Node, p: &Pane, path: &mut Vec<bool>) -> bool {
    match n {
        Node::Leaf(q) => q == p,
        Node::Split { a, b, .. } => {
            for (side, child) in [(false, a), (true, b)] {
                path.push(side);
                if path_to(child, p, path) {
                    return true;
                }
                path.pop();
            }
            false
        }
    }
}

fn at_mut<'a>(mut n: &'a mut Node, path: &[bool]) -> Option<&'a mut Node> {
    for &side in path {
        match n {
            Node::Split { a, b, .. } => n = if side { b } else { a },
            Node::Leaf(_) => return None,
        }
    }
    Some(n)
}

fn rects(n: &Node, r: Rect, out: &mut Vec<(Pane, Rect)>) {
    match n {
        Node::Leaf(p) => out.push((p.clone(), r)),
        Node::Split { axis, ratio, a, b } => {
            let (ra, rb) = halves(r, *axis, *ratio);
            rects(a, ra, out);
            rects(b, rb, out);
        }
    }
}

/// The two halves of `r`, with `GAP` between them.
pub fn halves(r: Rect, axis: Axis, ratio: f32) -> (Rect, Rect) {
    match axis {
        Axis::Row => {
            let w = ((r.w - GAP) * ratio).max(0.);
            let a = Rect { w, ..r };
            let b = Rect {
                x: r.x + w + GAP,
                w: (r.w - w - GAP).max(0.),
                ..r
            };
            (a, b)
        }
        Axis::Col => {
            let h = ((r.h - GAP) * ratio).max(0.);
            let a = Rect { h, ..r };
            let b = Rect {
                y: r.y + h + GAP,
                h: (r.h - h - GAP).max(0.),
                ..r
            };
            (a, b)
        }
    }
}

/// The zone of `r` under the point `(x, y)`. The outer quarter of each side is an edge.
pub fn drop_zone(r: Rect, x: f32, y: f32) -> Zone {
    let fx = if r.w > 0. { (x - r.x) / r.w } else { 0.5 };
    let fy = if r.h > 0. { (y - r.y) / r.h } else { 0.5 };
    let edges = [
        (fx, Zone::Left),
        (1. - fx, Zone::Right),
        (fy, Zone::Top),
        (1. - fy, Zone::Bottom),
    ];
    let (d, zone) = edges.into_iter().fold((f32::MAX, Zone::Center), |best, e| {
        if e.0 < best.0 {
            e
        } else {
            best
        }
    });
    if d < 0.25 {
        zone
    } else {
        Zone::Center
    }
}

impl Layout {
    pub fn new(pane: Pane) -> Self {
        Layout {
            root: Node::Leaf(pane.clone()),
            focus: pane,
            zoom: false,
        }
    }

    /// Panes in reading order: first halves before second halves.
    pub fn panes(&self) -> Vec<&Pane> {
        let mut out = Vec::new();
        leaves(&self.root, &mut out);
        out
    }

    pub fn contains(&self, p: &Pane) -> bool {
        self.panes().contains(&p)
    }

    /// Pane rectangles inside `area`. A zoomed layout has only the focused pane.
    pub fn rects(&self, area: Rect) -> Vec<(Pane, Rect)> {
        if self.zoom {
            return vec![(self.focus.clone(), area)];
        }
        let mut out = Vec::new();
        rects(&self.root, area, &mut out);
        out
    }

    /// Put `pane` at `zone` of `target`. A pane already in the layout moves. False when nothing changed.
    pub fn insert(&mut self, target: &Pane, pane: Pane, zone: Zone) -> bool {
        if target == &pane || !self.contains(target) {
            return false;
        }
        if self.contains(&pane) {
            let root = std::mem::replace(&mut self.root, Node::Leaf(Pane::Chat));
            self.root = remove(root, &pane).expect("target is still in the tree");
        }
        let mut path = Vec::new();
        path_to(&self.root, target, &mut path);
        let Some(node) = at_mut(&mut self.root, &path) else {
            return false;
        };
        let old = std::mem::replace(node, Node::Leaf(pane.clone()));
        let new = Node::Leaf(pane.clone());
        *node = match zone {
            Zone::Center => new,
            Zone::Left => split(Axis::Row, new, old),
            Zone::Right => split(Axis::Row, old, new),
            Zone::Top => split(Axis::Col, new, old),
            Zone::Bottom => split(Axis::Col, old, new),
        };
        self.focus = pane;
        self.zoom = false;
        true
    }

    /// Split the focused pane: `Row` puts `pane` on the right, `Col` below.
    pub fn split(&mut self, axis: Axis, pane: Pane) -> bool {
        let zone = match axis {
            Axis::Row => Zone::Right,
            Axis::Col => Zone::Bottom,
        };
        let focus = self.focus.clone();
        self.insert(&focus, pane, zone)
    }

    /// Remove pane `p`. The last pane stays. Focus moves to a neighbour.
    pub fn close(&mut self, p: &Pane) -> bool {
        let panes = self.panes();
        let Some(i) = panes.iter().position(|q| *q == p) else {
            return false;
        };
        if panes.len() == 1 {
            return false;
        }
        let next = panes[if i == 0 { 1 } else { i - 1 }].clone();
        let root = std::mem::replace(&mut self.root, Node::Leaf(Pane::Chat));
        self.root = remove(root, p).expect("another pane is left");
        if &self.focus == p {
            self.focus = next;
            self.zoom = false;
        }
        true
    }

    /// Keep only the panes `keep` accepts. False when none is left.
    pub fn retain(&mut self, keep: impl Fn(&Pane) -> bool) -> bool {
        let gone: Vec<Pane> = self
            .panes()
            .into_iter()
            .filter(|p| !keep(p))
            .cloned()
            .collect();
        for p in &gone {
            if !self.close(p) {
                return false;
            }
        }
        true
    }

    /// Focus the next pane in reading order (`step` 1) or the previous one (`step` -1). Wraps.
    pub fn cycle(&mut self, step: isize) {
        let panes = self.panes();
        let i = panes.iter().position(|p| **p == self.focus).unwrap_or(0);
        let n = panes.len() as isize;
        self.focus = panes[(i as isize + step).rem_euclid(n) as usize].clone();
        self.zoom = false;
    }

    /// Focus the nearest pane in `dir` that overlaps the focused pane. False when there is none.
    pub fn focus_dir(&mut self, dir: Dir, area: Rect) -> bool {
        let all = Layout {
            zoom: false,
            ..self.clone()
        }
        .rects(area);
        let Some(f) = all.iter().find(|(p, _)| *p == self.focus).map(|(_, r)| *r) else {
            return false;
        };
        // Distance along `dir`, then distance between centres across it.
        let score = |r: &Rect| -> Option<(f32, f32)> {
            let overlap_y = r.y < f.y + f.h && r.y + r.h > f.y;
            let overlap_x = r.x < f.x + f.w && r.x + r.w > f.x;
            let cy = ((r.y + r.h / 2.) - (f.y + f.h / 2.)).abs();
            let cx = ((r.x + r.w / 2.) - (f.x + f.w / 2.)).abs();
            match dir {
                Dir::Right if overlap_y && r.x >= f.x + f.w => Some((r.x - f.x - f.w, cy)),
                Dir::Left if overlap_y && r.x + r.w <= f.x => Some((f.x - r.x - r.w, cy)),
                Dir::Down if overlap_x && r.y >= f.y + f.h => Some((r.y - f.y - f.h, cx)),
                Dir::Up if overlap_x && r.y + r.h <= f.y => Some((f.y - r.y - r.h, cx)),
                _ => None,
            }
        };
        let best = all
            .iter()
            .filter_map(|(p, r)| Some((score(r)?, p)))
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        match best {
            Some((_, p)) => {
                self.focus = p.clone();
                self.zoom = false;
                true
            }
            None => false,
        }
    }

    /// Move the nearest divider of the focused pane on `dir`'s axis by `delta` of its split. False when there is none.
    pub fn resize(&mut self, dir: Dir, delta: f32) -> bool {
        let (axis, sign) = match dir {
            Dir::Left => (Axis::Row, -1.),
            Dir::Right => (Axis::Row, 1.),
            Dir::Up => (Axis::Col, -1.),
            Dir::Down => (Axis::Col, 1.),
        };
        let mut path = Vec::new();
        if !path_to(&self.root, &self.focus, &mut path) {
            return false;
        }
        while !path.is_empty() {
            path.pop();
            if let Some(Node::Split { axis: a, ratio, .. }) = at_mut(&mut self.root, &path) {
                if *a == axis {
                    *ratio = clamp(*ratio + sign * delta);
                    return true;
                }
            }
        }
        false
    }

    /// Set the ratio of the split at `path`, as a divider drag does.
    pub fn set_ratio(&mut self, path: &[bool], r: f32) {
        if let Some(Node::Split { ratio, .. }) = at_mut(&mut self.root, path) {
            *ratio = clamp(r);
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"root": node_json(&self.root), "focus": pane_json(&self.focus), "zoom": self.zoom})
    }

    /// A layout saved by `to_json`. `None` for anything else.
    pub fn from_json(v: &Value) -> Option<Layout> {
        let root = node_from(&v["root"], 0)?;
        let mut layout = Layout::new(Pane::Chat);
        layout.root = root;
        let panes = layout.panes();
        for (i, p) in panes.iter().enumerate() {
            if panes[..i].contains(p) {
                return None;
            }
        }
        layout.focus = pane_from(&v["focus"])
            .filter(|p| panes.contains(&p))
            .unwrap_or_else(|| panes[0].clone());
        layout.zoom = v["zoom"] == true;
        Some(layout)
    }
}

fn pane_json(p: &Pane) -> Value {
    match p {
        Pane::Term(id) => json!({"pane": "term", "id": id}),
        Pane::Chat => json!({"pane": "chat"}),
        Pane::Diff => json!({"pane": "diff"}),
        Pane::Browser => json!({"pane": "browser"}),
    }
}

fn pane_from(v: &Value) -> Option<Pane> {
    Some(match v["pane"].as_str()? {
        "term" => Pane::Term(v["id"].as_str()?.to_owned()),
        "chat" => Pane::Chat,
        "diff" => Pane::Diff,
        "browser" => Pane::Browser,
        _ => return None,
    })
}

fn node_json(n: &Node) -> Value {
    match n {
        Node::Leaf(p) => pane_json(p),
        Node::Split { axis, ratio, a, b } => json!({
            "split": if *axis == Axis::Row { "row" } else { "col" },
            "ratio": ratio,
            "a": node_json(a),
            "b": node_json(b),
        }),
    }
}

fn node_from(v: &Value, depth: usize) -> Option<Node> {
    if depth > MAX_DEPTH {
        return None;
    }
    let axis = match v["split"].as_str() {
        None => return pane_from(v).map(Node::Leaf),
        Some("row") => Axis::Row,
        Some("col") => Axis::Col,
        Some(_) => return None,
    };
    Some(Node::Split {
        axis,
        ratio: clamp(v["ratio"].as_f64()? as f32),
        a: Box::new(node_from(&v["a"], depth + 1)?),
        b: Box::new(node_from(&v["b"], depth + 1)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str) -> Pane {
        Pane::Term(id.into())
    }

    const AREA: Rect = Rect {
        x: 0.,
        y: 0.,
        w: 1006.,
        h: 806.,
    };

    /// a | (b over c), focus on c.
    fn three() -> Layout {
        let mut l = Layout::new(t("a"));
        assert!(l.split(Axis::Row, t("b")));
        assert!(l.split(Axis::Col, t("c")));
        l
    }

    #[test]
    fn splits_nest_and_focus_the_new_pane() {
        let l = three();
        assert_eq!(l.panes(), [&t("a"), &t("b"), &t("c")]);
        assert_eq!(l.focus, t("c"));
        let r = l.rects(AREA);
        assert_eq!(
            r[0].1,
            Rect {
                x: 0.,
                y: 0.,
                w: 500.,
                h: 806.
            }
        );
        assert_eq!(
            r[1].1,
            Rect {
                x: 506.,
                y: 0.,
                w: 500.,
                h: 400.
            }
        );
        assert_eq!(
            r[2].1,
            Rect {
                x: 506.,
                y: 406.,
                w: 500.,
                h: 400.
            }
        );
    }

    #[test]
    fn focus_moves_by_direction_and_cycles() {
        let mut l = three();
        assert!(l.focus_dir(Dir::Up, AREA));
        assert_eq!(l.focus, t("b"));
        assert!(!l.focus_dir(Dir::Right, AREA));
        assert!(l.focus_dir(Dir::Left, AREA));
        assert_eq!(l.focus, t("a"));
        assert!(l.focus_dir(Dir::Right, AREA));
        assert_eq!(l.focus, t("b"));
        l.cycle(1);
        assert_eq!(l.focus, t("c"));
        l.cycle(1);
        assert_eq!(l.focus, t("a"));
        l.cycle(-1);
        assert_eq!(l.focus, t("c"));
    }

    #[test]
    fn close_keeps_the_last_pane_and_refocuses() {
        let mut l = three();
        assert!(l.close(&t("c")));
        assert_eq!(l.focus, t("b"));
        assert_eq!(
            l.root,
            split(Axis::Row, Node::Leaf(t("a")), Node::Leaf(t("b")))
        );
        assert!(l.close(&t("a")));
        assert_eq!(l.focus, t("b"));
        assert!(!l.close(&t("b")));
        assert!(!l.close(&t("zz")));
    }

    #[test]
    fn resize_moves_the_nearest_matching_divider_and_clamps() {
        let mut l = three();
        assert!(l.resize(Dir::Down, 0.1));
        assert!(l.resize(Dir::Left, 0.2));
        let Node::Split {
            ratio: outer, b, ..
        } = &l.root
        else {
            panic!()
        };
        let Node::Split { ratio: inner, .. } = &**b else {
            panic!()
        };
        assert!((outer - 0.3).abs() < 1e-6 && (inner - 0.6).abs() < 1e-6);
        assert!(l.resize(Dir::Left, 5.));
        l.set_ratio(&[true], -3.);
        let Node::Split {
            ratio: outer, b, ..
        } = &l.root
        else {
            panic!()
        };
        let Node::Split { ratio: inner, .. } = &**b else {
            panic!()
        };
        assert_eq!((*outer, *inner), (MIN_RATIO, MIN_RATIO));
        let mut single = Layout::new(t("a"));
        assert!(!single.resize(Dir::Right, 0.1));
    }

    #[test]
    fn zoom_shows_only_the_focused_pane() {
        let mut l = three();
        l.zoom = true;
        assert_eq!(l.rects(AREA), [(t("c"), AREA)]);
        l.cycle(1);
        assert!(!l.zoom);
    }

    #[test]
    fn dropping_moves_a_pane_to_an_edge_or_replaces_it() {
        let mut l = three();
        assert!(l.insert(&t("a"), t("c"), Zone::Top));
        assert_eq!(l.panes(), [&t("c"), &t("a"), &t("b")]);
        assert!(l.insert(&t("b"), Pane::Diff, Zone::Center));
        assert_eq!(l.panes(), [&t("c"), &t("a"), &Pane::Diff]);
        assert_eq!(l.focus, Pane::Diff);
        assert!(!l.insert(&t("a"), t("a"), Zone::Left));
        assert!(!l.insert(&t("gone"), t("x"), Zone::Left));
        let r = Rect {
            x: 100.,
            y: 0.,
            w: 400.,
            h: 400.,
        };
        assert_eq!(drop_zone(r, 480., 200.), Zone::Right);
        assert_eq!(drop_zone(r, 110., 200.), Zone::Left);
        assert_eq!(drop_zone(r, 300., 390.), Zone::Bottom);
        assert_eq!(drop_zone(r, 300., 5.), Zone::Top);
        assert_eq!(drop_zone(r, 300., 200.), Zone::Center);
    }

    #[test]
    fn retain_drops_panes_of_gone_agents() {
        let mut l = three();
        assert!(l.retain(|p| p != &t("b")));
        assert_eq!(l.panes(), [&t("a"), &t("c")]);
        assert!(!l.retain(|_| false));
    }

    #[test]
    fn json_round_trips_and_refuses_bad_input() {
        let mut l = three();
        l.insert(&t("a"), Pane::Browser, Zone::Bottom);
        l.resize(Dir::Down, 0.2);
        l.zoom = true;
        assert_eq!(Layout::from_json(&l.to_json()), Some(l.clone()));
        let dup =
            json!({"root": {"split":"row","ratio":0.5,"a":{"pane":"chat"},"b":{"pane":"chat"}}});
        assert_eq!(Layout::from_json(&dup), None);
        assert_eq!(Layout::from_json(&json!({"root": {"pane": "x"}})), None);
        let mut deep = json!({"pane": "chat"});
        for i in 0..40 {
            deep =
                json!({"split":"row","ratio":0.5,"a":deep,"b":{"pane":"term","id":i.to_string()}});
        }
        assert_eq!(Layout::from_json(&json!({ "root": deep })), None);
        let lost_focus = json!({"root": {"pane":"diff"}, "focus": {"pane":"chat"}});
        assert_eq!(
            Layout::from_json(&lost_focus).map(|l| l.focus),
            Some(Pane::Diff)
        );
    }
}
