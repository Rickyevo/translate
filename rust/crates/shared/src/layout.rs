//! Placement geometry, in physical pixels of one monitor. Pure functions (copied from app/src-tauri/src/layout.rs).

#[derive(Clone, Copy, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Rect { x, y, w, h }
    }
    pub fn r(&self) -> f64 {
        self.x + self.w
    }
    pub fn b(&self) -> f64 {
        self.y + self.h
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.r() && self.r() > o.x && self.y < o.b() && self.b() > o.y
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(x, y, self.r().max(o.r()) - x, self.b().max(o.b()) - y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Below,
    Above,
}

pub struct PanelInput {
    pub work: Rect,
    pub bar: Rect,
    pub canvas: Option<Rect>,
    pub caret: Option<Rect>,
    pub clickable: bool,
    pub w: f64,
    pub h: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub scale: f64,
}

pub struct PanelPlacement {
    pub x: f64,
    pub y: f64,
    pub dir: Dir,
    pub band: Rect,
    pub caret_known: bool,
}

pub fn usable_caret(bar: &Rect, caret: Option<Rect>, scale: f64) -> Option<Rect> {
    let c = caret?;
    if c.h <= 0.0 || c.h > 200.0 * scale {
        return None;
    }
    let near_y = (c.b() >= bar.y - 3.0 * bar.h.max(30.0 * scale))
        && (c.y <= bar.b() + 3.0 * bar.h.max(30.0 * scale));
    let near_x = c.x >= bar.x - 400.0 * scale && c.x <= bar.r() + 400.0 * scale;
    if near_y && near_x {
        Some(c)
    } else {
        None
    }
}

pub fn place_panel(i: &PanelInput) -> PanelPlacement {
    let m = (8.0 * i.scale).round();
    let (top, bottom) = (i.work.y + m, i.work.b() - m);
    let caret = usable_caret(&i.bar, i.caret, i.scale);
    let assumed_h = i.bar.h.max(24.0 * i.scale);
    let band = match caret {
        Some(c) => Rect::new(
            i.bar.x.min(c.x),
            c.y,
            i.bar.r().max(c.r()) - i.bar.x.min(c.x),
            c.h,
        ),
        None => Rect::new(i.bar.x, i.bar.y - assumed_h, i.bar.w, assumed_h),
    };
    let below_block = match caret {
        Some(_) => i.bar.union(&band),
        None => i.bar,
    };
    let above_block = i.bar.union(&band);
    let gap = i.offset_y.max(0.0);
    let fits_below = |blk: &Rect| blk.b() + gap + i.h <= bottom;
    let fits_above = |blk: &Rect| blk.y - gap - i.h >= top;

    let mut choice: Option<(f64, Dir)> = None;
    if i.clickable {
        if let Some(cv) = i.canvas {
            let (bb, ab) = (cv.union(&below_block), cv.union(&above_block));
            if fits_below(&bb) {
                choice = Some((bb.b() + gap, Dir::Below));
            } else if fits_above(&ab) {
                choice = Some((ab.y - gap - i.h, Dir::Above));
            }
        }
    }
    if choice.is_none() {
        if fits_below(&below_block) {
            choice = Some((below_block.b() + gap, Dir::Below));
        } else if fits_above(&above_block) {
            choice = Some((above_block.y - gap - i.h, Dir::Above));
        } else {
            let room_below = bottom - below_block.b();
            let room_above = above_block.y - top;
            if room_below >= room_above {
                choice = Some(((below_block.b() + gap).min(bottom - i.h).max(top), Dir::Below));
            } else {
                choice = Some(((above_block.y - gap - i.h).max(top).min(bottom - i.h), Dir::Above));
            }
        }
    }
    let (y, dir) = choice.unwrap();
    let x = (i.bar.x + i.offset_x).min(i.work.r() - m - i.w).max(i.work.x + m);
    PanelPlacement {
        x: x.round(),
        y: y.round(),
        dir,
        band,
        caret_known: caret.is_some(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Outer,
    Beside,
    Scroll,
    Overlay,
    None,
}

pub struct PreviewInput {
    pub work: Rect,
    pub panel: Rect,
    pub avoid: Vec<Rect>,
    pub stack: Dir,
    pub width: f64,
    pub need_h: f64,
    pub min_h: f64,
    pub requested: bool,
    pub margin: f64,
    pub gap: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Placement {
    pub kind: Kind,
    pub rect: Rect,
    pub scroll: bool,
}

fn free_intervals(x: f64, w: f64, top: f64, btm: f64, blockers: &[Rect], gap: f64) -> Vec<(f64, f64)> {
    let mut cuts: Vec<(f64, f64)> = blockers
        .iter()
        .filter(|b| x < b.r() && x + w > b.x)
        .map(|b| (b.y - gap, b.b() + gap))
        .collect();
    cuts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let mut out = vec![];
    let mut cur = top;
    for (a, b) in cuts {
        if a > cur {
            out.push((cur, a.min(btm)));
        }
        cur = cur.max(b);
        if cur >= btm {
            break;
        }
    }
    if cur < btm {
        out.push((cur, btm));
    }
    out.into_iter().filter(|(a, b)| b - a > 0.0).collect()
}

struct Opt {
    kind: Kind,
    x: f64,
    avail: f64,
    y: Box<dyn Fn(f64) -> f64>,
}

pub fn place_preview(i: &PreviewInput) -> Placement {
    let (m, gap) = (i.margin, i.gap);
    let (wl, wt, wr, wb) = (i.work.x + m, i.work.y + m, i.work.r() - m, i.work.b() - m);
    let w = i.width.min(wr - wl);
    let mut blockers = i.avoid.clone();
    blockers.push(i.panel);
    let mut opts: Vec<Opt> = vec![];
    {
        let x = (i.panel.x.min(wr - w)).max(wl);
        let iv = free_intervals(x, w, wt, wb, &blockers, gap);
        if i.stack == Dir::Below {
            let start = i.panel.b() + gap;
            if let Some(seg) = iv.iter().find(|(a, b)| *a <= start + 0.5 && *b > start) {
                opts.push(Opt {
                    kind: Kind::Outer,
                    x,
                    avail: seg.1 - start,
                    y: Box::new(move |_| start),
                });
            }
        } else {
            let end = i.panel.y - gap;
            if let Some(seg) = iv.iter().find(|(a, b)| *b >= end - 0.5 && *a < end) {
                opts.push(Opt {
                    kind: Kind::Outer,
                    x,
                    avail: end - seg.0,
                    y: Box::new(move |h| end - h),
                });
            }
        }
    }
    let mut beside: Vec<Opt> = vec![];
    for right in [true, false] {
        let x = if right {
            i.panel.r() + gap
        } else {
            i.panel.x - gap - w
        };
        if x < wl || x + w > wr {
            continue;
        }
        let mut iv = free_intervals(x, w, wt, wb, &blockers, gap);
        let anchor = i.panel.y;
        let seg = match iv.iter().find(|(a, b)| *a <= anchor && anchor <= *b) {
            Some(s) => Some(*s),
            None => {
                iv.sort_by(|p, q| {
                    ((p.0 + p.1) / 2.0 - anchor)
                        .abs()
                        .partial_cmp(&((q.0 + q.1) / 2.0 - anchor).abs())
                        .unwrap()
                });
                iv.first().copied()
            }
        };
        if let Some((a, b)) = seg {
            let py = i.panel.y;
            beside.push(Opt {
                kind: Kind::Beside,
                x,
                avail: b - a,
                y: Box::new(move |h| a.max(py.min(b - h))),
            });
        }
    }
    beside.sort_by(|p, q| q.avail.partial_cmp(&p.avail).unwrap());
    opts.extend(beside);
    for o in &opts {
        if o.avail >= i.need_h {
            return Placement {
                kind: o.kind,
                rect: Rect::new(o.x, (o.y)(i.need_h), w, i.need_h),
                scroll: false,
            };
        }
    }
    if let Some(best) = opts.iter().max_by(|p, q| p.avail.partial_cmp(&q.avail).unwrap()) {
        if best.avail >= i.min_h {
            let h = best.avail.floor();
            return Placement {
                kind: Kind::Scroll,
                rect: Rect::new(best.x, (best.y)(h), w, h),
                scroll: true,
            };
        }
    }
    if i.requested {
        let h = (i.panel.h - 25.0).max(40.0);
        return Placement {
            kind: Kind::Overlay,
            rect: Rect::new(i.panel.x, i.panel.y, i.panel.w, h),
            scroll: i.need_h > h,
        };
    }
    Placement {
        kind: Kind::None,
        rect: Rect::new(i.panel.x, i.panel.y, 0.0, 0.0),
        scroll: false,
    }
}
