//! Drawing primitives: flat rectangles, pixel-exact rounded corners, discs,
//! rings, glows, gradients, icons and text. Everything is a `Quad`; the native
//! renderer samples coverage masks, so one tint colour draws any shape.
use crate::{
    glyph_cache::{self, Runtime},
    maskdata as mask,
    text::{self, Face, Source},
};
use reborn_graphics::{Quad, Tex, Warp};

/// The icon catalogue; every glyph the asset script draws, used or not.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Back,
    Chevron,
    Check,
    Close,
    Play,
    Pause,
    Prev,
    Next,
    PlayLarge,
    PauseLarge,
    PrevLarge,
    NextLarge,
    Shuffle,
    Repeat,
    RepeatOne,
    Gapless,
    Eq,
    Normalise,
    Moon,
    Bluetooth,
    Wifi,
    Lock,
    Bolt,
    Folder,
    Note,
    Speaker,
    Headphones,
    Sd,
    Usb,
    Warning,
    Info,
    Sun,
    Drive,
    Power,
    Download,
    Refresh,
    Search,
    Vinyl,
    Person,
    Crossfade,
    Shift,
    ShiftOn,
    Backspace,
    Eye,
    EyeOff,
    Star,
    StarOn,
    Globe,
    Trend,
    Broadcast,
    Heart,
    HeartOn,
    Plus,
    Palette,
    Sliders,
    /// An audiobook without a cover (Y2Reborn #162).
    Book,
}

impl Icon {
    fn src(self) -> [u16; 4] {
        match self {
            Self::Back => mask::BACK,
            Self::Chevron => mask::CHEVRON,
            Self::Check => mask::CHECK,
            Self::Close => mask::CLOSE,
            Self::Play => mask::PLAY,
            Self::Pause => mask::PAUSE,
            Self::Prev => mask::PREV,
            Self::Next => mask::NEXT,
            Self::PlayLarge => mask::PLAY_L,
            Self::PauseLarge => mask::PAUSE_L,
            Self::PrevLarge => mask::PREV_L,
            Self::NextLarge => mask::NEXT_L,
            Self::Shuffle => mask::SHUFFLE,
            Self::Repeat => mask::REPEAT,
            Self::RepeatOne => mask::REPEAT_ONE,
            Self::Gapless => mask::GAPLESS,
            Self::Eq => mask::EQ,
            Self::Normalise => mask::NORM,
            Self::Moon => mask::MOON,
            Self::Bluetooth => mask::BLUETOOTH,
            Self::Wifi => mask::WIFI,
            Self::Lock => mask::LOCK,
            Self::Bolt => mask::BOLT,
            Self::Folder => mask::FOLDER,
            Self::Note => mask::NOTE,
            Self::Speaker => mask::SPEAKER,
            Self::Headphones => mask::HEADPHONES,
            Self::Sd => mask::SD,
            Self::Usb => mask::USB,
            Self::Warning => mask::WARNING,
            Self::Info => mask::INFO,
            Self::Sun => mask::SUN,
            Self::Drive => mask::DRIVE,
            Self::Power => mask::POWER,
            Self::Download => mask::DOWNLOAD,
            Self::Refresh => mask::REFRESH,
            Self::Search => mask::SEARCH,
            Self::Vinyl => mask::VINYL,
            Self::Person => mask::PERSON,
            Self::Crossfade => mask::CROSSFADE,
            Self::Shift => mask::SHIFT,
            Self::ShiftOn => mask::SHIFT_ON,
            Self::Backspace => mask::BACKSPACE,
            Self::Eye => mask::EYE,
            Self::EyeOff => mask::EYE_OFF,
            Self::Star => mask::STAR,
            Self::StarOn => mask::STAR_ON,
            Self::Globe => mask::GLOBE,
            Self::Trend => mask::TREND,
            Self::Broadcast => mask::BROADCAST,
            Self::Heart => mask::HEART,
            Self::HeartOn => mask::HEART_ON,
            Self::Plus => mask::PLUS,
            Self::Palette => mask::PALETTE,
            Self::Sliders => mask::SLIDERS,
            Self::Book => mask::BOOK,
        }
    }

    /// The sprites drawn bigger than `src`, smallest first, for the sizes the UI shows an icon at above
    /// its 32 px grid (empty-cover tiles, the charging bolt, skins' big icons).
    fn larger(self) -> &'static [[u16; 4]] {
        match self {
            Self::Play => &[mask::PLAY_L],
            Self::Pause => &[mask::PAUSE_L],
            Self::Prev => &[mask::PREV_L],
            Self::Next => &[mask::NEXT_L],
            Self::Note => &[
                mask::NOTE_36,
                mask::NOTE_40,
                mask::NOTE_48,
                mask::NOTE_64,
                mask::NOTE_80,
            ],
            Self::Book => &[mask::BOOK_36, mask::BOOK_40, mask::BOOK_48, mask::BOOK_64],
            Self::HeartOn => &[mask::HEART_ON_48],
            Self::Bolt => &[mask::BOLT_40],
            Self::Warning => &[mask::WARNING_36],
            Self::Info => &[mask::INFO_36],
            _ => &[],
        }
    }

    /// The sprite to draw an icon asked for at `size` pixels, and the size to draw it at. A sprite drawn
    /// at any size but its own is resampled by the bilinear filter and comes out soft, so a size within
    /// a tenth of a sprite's edge snaps to that edge (drawn 1:1, sharp); a size between sprites uses the
    /// smallest that is not smaller (resampled down, never stretched up); past the biggest, the biggest.
    /// Sizes up to the 32 px grid draw as asked.
    fn fit(self, size: f32) -> ([u16; 4], f32) {
        let native = self.src();
        let larger = self.larger();
        if size <= f32::from(native[2]) {
            return (native, size);
        }
        let near = larger
            .iter()
            .filter(|s| (f32::from(s[2]) - size).abs() <= size * 0.1)
            .min_by(|a, b| {
                let gap = |s: &&[u16; 4]| (f32::from(s[2]) - size).abs();
                gap(a).total_cmp(&gap(b))
            });
        if let Some(sprite) = near {
            return (*sprite, f32::from(sprite[2]));
        }
        let sprite = larger
            .iter()
            .find(|s| size <= f32::from(s[2]))
            .or(larger.last())
            .copied()
            .unwrap_or(native);
        (sprite, size)
    }
}

/// Quarter index within a corner table.
#[derive(Clone, Copy)]
enum Corner {
    TopLeft = 0,
    TopRight = 1,
    BottomLeft = 2,
    BottomRight = 3,
}

fn radius_slot(r: f32) -> usize {
    let r = r.round().max(1.);
    mask::CORNER_RADII
        .iter()
        .enumerate()
        .min_by(|a, b| {
            (f32::from(*a.1) - r)
                .abs()
                .total_cmp(&(f32::from(*b.1) - r).abs())
        })
        .map_or(0, |(i, _)| i)
}

/// How wide the right corners and how tall the bottom ones are in a `w` × `h` box with corners
/// `r` square. The table has no 27 or 31 px corner, so those snap up to 28 and 32, more than half
/// of a box 54 or 62 px across (or 55, 63): there the right and bottom corners leave out what the
/// left and top ones already cover. No two pieces overlap, so a translucent colour blends once,
/// and circles and pills of those sizes keep their round ends.
fn far_corner(r: f32, w: f32, h: f32) -> (f32, f32) {
    (r.min(w - r), r.min(h - r))
}

pub struct Canvas {
    pub draw: Vec<Quad>,
    /// Where shared components drew things that move (Beta 7.2); one pass
    /// eases them once the frame is built (`motion::apply`).
    pub moving: Vec<Moving>,
    /// A skin draws Cover Flow's captions itself (`"captions": false`, Y2Reborn #100).
    pub(crate) skin_captions: bool,
    /// A skin's sprite sheet was drawn: the next frame differs (Y2Reborn #141).
    pub(crate) animated: bool,
    /// Where Cover Flow's captions ride while the row glides, for a skin's
    /// own captions: how far right of the centre and how much they show
    /// (Y2Reborn #112). `None` at rest or off Cover Flow.
    pub(crate) flow_caption: Option<(f32, f32)>,
}

/// A run of quads `[start, end)` that one kind of motion moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Moving {
    /// A focus highlight at `y` (it glides to the next row); `layer` 0 is
    /// the screen, 1 a sheet over it.
    Focus {
        start: usize,
        end: usize,
        y: f32,
        layer: u8,
    },
    /// The status bar, kept above rows that scroll under it.
    StatusBar { start: usize, end: usize },
    /// List rows in the window `top..bottom`, `row_h` apart, starting at row
    /// `first` (one row more is drawn on each side to scroll into view;
    /// whatever is wholly outside the window is hidden).
    List {
        start: usize,
        end: usize,
        top: f32,
        bottom: f32,
        row_h: f32,
        first: usize,
    },
    /// A skin's list rows (Y2Reborn #114): as `List`, but while they glide a quad not wholly
    /// inside `top..bottom` is hidden, so no row slides over what the skin draws around it.
    /// `layer` as for `Focus` (2 the screen's list, 3 a sheet's): each list glides on its own, so
    /// a sheet over a list neither stands still nor moves the list under it (Y2Reborn #237).
    Rows {
        start: usize,
        end: usize,
        top: f32,
        bottom: f32,
        row_h: f32,
        first: usize,
        layer: u8,
    },
    /// List rows of differing heights in the window `top..bottom`, scrolled
    /// `offset` pixels; long jumps glide only their last `row_h`.
    Scroll {
        start: usize,
        end: usize,
        top: f32,
        bottom: f32,
        offset: f32,
        row_h: f32,
    },
    /// The corners rounding off a cover (an artist): `on` while the focus
    /// highlight is under them, else `off`, also while it glides past.
    Corners {
        start: usize,
        end: usize,
        on: u32,
        off: u32,
    },
    /// A sheet `height` tall rising from the bottom over its scrim.
    Sheet {
        scrim: usize,
        start: usize,
        end: usize,
        height: f32,
    },
    /// A dialog fading in over its scrim.
    Dialog {
        scrim: usize,
        start: usize,
        end: usize,
    },
    /// A message dropping in at the top.
    Toast { start: usize, end: usize },
    /// A switch: track quads `[start, knob)`, knob quads `[knob, end)`.
    Switch {
        start: usize,
        knob: usize,
        end: usize,
        on: bool,
        x: f32,
        y: f32,
    },
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

/// Rotate existing textured quads about a shared point, preserving the bounds
/// used for clipping and any earlier per-corner transform.
pub(crate) fn rotate(quads: &mut [Quad], angle: f32, cx: f32, cy: f32) {
    if angle == 0. {
        return;
    }
    let (sin, cos) = angle.sin_cos();
    for q in quads {
        let (corners, colors) = match q.warp {
            Some(w) => (w.corners, w.colors),
            None => (
                [
                    [q.x, q.y],
                    [q.x + q.w, q.y],
                    [q.x + q.w, q.y + q.h],
                    [q.x, q.y + q.h],
                ],
                [q.color; 4],
            ),
        };
        let corners = corners.map(|[x, y]| {
            let (dx, dy) = (x - cx, y - cy);
            [cx + dx * cos - dy * sin, cy + dx * sin + dy * cos]
        });
        let xs = corners.map(|p| p[0]);
        let ys = corners.map(|p| p[1]);
        let (x0, x1) = (
            xs.iter().copied().fold(f32::MAX, f32::min),
            xs.iter().copied().fold(f32::MIN, f32::max),
        );
        let (y0, y1) = (
            ys.iter().copied().fold(f32::MAX, f32::min),
            ys.iter().copied().fold(f32::MIN, f32::max),
        );
        (q.x, q.y, q.w, q.h) = (x0, y0, x1 - x0, y1 - y0);
        q.warp = Some(Warp { corners, colors });
    }
}

impl Canvas {
    pub fn new() -> Self {
        Self {
            draw: Vec::with_capacity(1200),
            moving: Vec::new(),
            skin_captions: false,
            animated: false,
            flow_caption: None,
        }
    }
    pub fn from_quads(draw: Vec<Quad>) -> Self {
        Self {
            draw,
            moving: Vec::new(),
            skin_captions: false,
            animated: false,
            flow_caption: None,
        }
    }
    /// A skin's `native` element: whether the skin writes Cover Flow's captions itself, with
    /// no glide left from an earlier drawing (Reborn's drawing sets it, Y2Reborn #112).
    pub(crate) fn skin_flow_captions(&mut self, own: bool) {
        self.skin_captions = own;
        self.flow_caption = None;
    }
    /// Note quads that move (see `Moving`).
    pub fn mark_moving(&mut self, mark: Moving) {
        self.moving.push(mark);
    }
    pub fn finish(self) -> Vec<Quad> {
        self.draw
    }
    /// Cut everything drawn since `since` to the columns `left..right`: a quad wholly outside goes,
    /// one across an edge keeps its inside part (its picture cut to match), as moving text needs.
    pub fn clip_x(&mut self, since: usize, left: f32, right: f32) {
        let tail = self.draw.split_off(since.min(self.draw.len()));
        self.draw.extend(tail.into_iter().filter_map(|mut q| {
            if q.warp.is_some() {
                return Some(q);
            }
            if q.x >= right || q.x + q.w <= left || q.w <= 0. {
                return None;
            }
            let (cut_l, cut_r) = ((left - q.x).max(0.), (q.x + q.w - right).max(0.));
            if q.tex != Tex::Solid {
                let per = f32::from(q.src[2]) / q.w;
                let from = (cut_l * per).round() as u16;
                let less = ((cut_l + cut_r) * per).round() as u16;
                q.src[0] += from;
                q.src[2] = q.src[2].saturating_sub(less);
            }
            q.x += cut_l;
            q.w -= cut_l + cut_r;
            Some(q)
        }));
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if w > 0. && h > 0. && color & 0xFF != 0 {
            self.draw.push(Quad::rect(x, y, w, h, color));
        }
    }
    fn masked(&mut self, src: [u16; 4], x: f32, y: f32, w: f32, h: f32, color: u32) {
        // A sprite the atlas does not have (zero-sized) draws nothing.
        if w > 0. && h > 0. && src[2] > 0 && src[3] > 0 && color & 0xFF != 0 {
            self.draw
                .push(Quad::masked(Tex::Mask, src, x, y, w, h, color));
        }
    }
    /// Mark the most recent quad as the screen's focus target.
    pub fn mark_focus(&mut self, since: usize) {
        if let Some(q) = self.draw.get_mut(since) {
            q.focus_target = true;
        }
    }

    // ----------------------------------------------------------------- shapes

    /// Filled rounded rectangle built from non-overlapping pieces, so
    /// translucent colours blend once everywhere.
    pub fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        let (x, y, w, h) = (x.round(), y.round(), w.round(), h.round());
        let r = r.min(w / 2.).min(h / 2.).floor();
        if r < 2. {
            return self.rect(x, y, w, h, color);
        }
        let slot = radius_slot(r);
        let r = f32::from(mask::CORNER_RADII[slot]);
        let (_, bottom) = far_corner(r, w, h);
        self.rect(x + r, y, w - 2. * r, r, color);
        self.rect(x, y + r, w, h - r - bottom, color);
        self.rect(x + r, y + h - bottom, w - 2. * r, bottom, color);
        self.corners(&mask::CORNERS[slot], (x, y, w, h), r, color);
    }

    /// The quarter sprites `c`, `r` square, in the corners of the box `b`; the right and bottom
    /// ones cut on their inner side to the size `far_corner` leaves them.
    fn corners(&mut self, c: &[[u16; 4]; 4], b: (f32, f32, f32, f32), r: f32, color: u32) {
        let (x, y, w, h) = b;
        let (right, bottom) = far_corner(r, w, h);
        // Whole pixels: the box is rounded and `r` is a table radius.
        let (cut_x, cut_y) = ((r - right) as u16, (r - bottom) as u16);
        let cut = |s: [u16; 4], dx: u16, dy: u16| {
            [
                s[0] + dx,
                s[1] + dy,
                s[2].saturating_sub(dx),
                s[3].saturating_sub(dy),
            ]
        };
        let top_right = cut(c[Corner::TopRight as usize], cut_x, 0);
        let bottom_left = cut(c[Corner::BottomLeft as usize], 0, cut_y);
        let bottom_right = cut(c[Corner::BottomRight as usize], cut_x, cut_y);
        self.masked(c[Corner::TopLeft as usize], x, y, r, r, color);
        self.masked(top_right, x + w - right, y, right, r, color);
        self.masked(bottom_left, x, y + h - bottom, r, bottom, color);
        self.masked(
            bottom_right,
            x + w - right,
            y + h - bottom,
            right,
            bottom,
            color,
        );
    }

    /// Rounded outline of `width` 1, 2 or 3 pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn rrect_outline(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        width: f32,
        color: u32,
    ) {
        let (x, y, w, h) = (x.round(), y.round(), w.round(), h.round());
        let t = width.round().clamp(1., 3.);
        let r = r.min(w / 2.).min(h / 2.).floor();
        if r < 3. {
            self.rect(x, y, w, t, color);
            self.rect(x, y + h - t, w, t, color);
            self.rect(x, y + t, t, h - 2. * t, color);
            self.rect(x + w - t, y + t, t, h - 2. * t, color);
            return;
        }
        let slot = radius_slot(r);
        let r = f32::from(mask::CORNER_RADII[slot]);
        let wi = (t as usize - 1).min(mask::CORNER_RING_WIDTHS.len() - 1);
        let c = &mask::CORNER_RINGS[slot][wi];
        self.rect(x + r, y, w - 2. * r, t, color);
        self.rect(x + r, y + h - t, w - 2. * r, t, color);
        self.rect(x, y + r, t, h - 2. * r, color);
        self.rect(x + w - t, y + r, t, h - 2. * r, color);
        self.corners(c, (x, y, w, h), r, color);
    }

    /// Hide the corners of the square at (x, y, size) behind `bg`, turning a
    /// picture drawn there into a rounded one. `bg` must be what lies behind.
    /// `round_off` for any radius up to half the size (a circle): above the largest corner mask
    /// that mask is scaled (Y2Reborn #186: round covers in skins).
    pub(crate) fn round_off_any(&mut self, x: f32, y: f32, size: f32, r: f32, bg: u32) {
        let r = r.min(size / 2.);
        let largest = f32::from(mask::CORNER_RADII[mask::CORNER_RADII.len() - 1]);
        if r <= largest {
            self.round_off(x, y, size, r, bg);
            return;
        }
        let c = &mask::INVERSE_CORNERS[mask::CORNER_RADII.len() - 1];
        self.masked(c[Corner::TopLeft as usize], x, y, r, r, bg);
        self.masked(c[Corner::TopRight as usize], x + size - r, y, r, r, bg);
        self.masked(c[Corner::BottomLeft as usize], x, y + size - r, r, r, bg);
        self.masked(
            c[Corner::BottomRight as usize],
            x + size - r,
            y + size - r,
            r,
            r,
            bg,
        );
    }
    pub fn round_off(&mut self, x: f32, y: f32, size: f32, r: f32, bg: u32) {
        let slot = radius_slot(r.min(size / 2.));
        let r = f32::from(mask::CORNER_RADII[slot]);
        let c = &mask::INVERSE_CORNERS[slot];
        self.masked(c[Corner::TopLeft as usize], x, y, r, r, bg);
        self.masked(c[Corner::TopRight as usize], x + size - r, y, r, r, bg);
        self.masked(c[Corner::BottomLeft as usize], x, y + size - r, r, r, bg);
        self.masked(
            c[Corner::BottomRight as usize],
            x + size - r,
            y + size - r,
            r,
            r,
            bg,
        );
    }

    /// A filled circle of radius `r` (exact corners up to r 32, scaled above).
    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        if r <= 32. {
            self.rrect(cx - r, cy - r, 2. * r, 2. * r, r, color);
        } else {
            self.masked(mask::DISC, cx - r, cy - r, 2. * r, 2. * r, color);
        }
    }

    /// A ring (scaled sprite) of radius `r`; `thickness` picks the closest stroke.
    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, thickness: f32, color: u32) {
        let scale = 2. * r / 64.;
        let strokes = [
            (3., mask::RING_THIN),
            (6., mask::RING_MED),
            (10., mask::RING_THICK),
        ];
        let (_, src) = strokes
            .iter()
            .min_by(|a, b| {
                (a.0 * scale - thickness)
                    .abs()
                    .total_cmp(&(b.0 * scale - thickness).abs())
            })
            .copied()
            .unwrap_or(strokes[0]);
        self.masked(src, cx - r, cy - r, 2. * r, 2. * r, color);
    }

    /// A clockwise arc from 12 o'clock covering `turn` (0..=1), drawn from one
    /// of the pre-rendered frames; `r` is the outer radius.
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, turn: f32, color: u32) {
        let frame = (turn.clamp(0., 1.) * mask::ARC_FRAMES as f32).round() as usize;
        if frame == 0 {
            return;
        }
        let src = mask::ARCS[frame.min(mask::ARC_FRAMES) - 1];
        self.masked(src, cx - r, cy - r, 2. * r, 2. * r, color);
    }

    /// Rotate a constant-length segment over the track. Sampling the arc
    /// atlas for each endpoint steps by 7.5 degrees and stalls at the seam.
    pub fn spinner(&mut self, cx: f32, cy: f32, r: f32, bright: u32, track: u32, phase: f32) {
        self.arc(cx, cy, r, 1., track);
        let start = self.draw.len();
        self.arc(cx, cy, r, 1. / 3., bright);
        rotate(
            &mut self.draw[start..],
            phase.rem_euclid(1.) * std::f32::consts::TAU,
            cx,
            cy,
        );
    }

    /// A soft radial glow; alpha falls from `color` at the centre to 0 at the edge.
    pub fn glow(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, color: u32) {
        self.masked(mask::GLOW, cx - rx, cy - ry, 2. * rx, 2. * ry, color);
    }

    pub fn fade_from_bottom(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        self.masked(mask::RAMP_UP, x, y, w, h, color);
    }
    pub fn icon(&mut self, icon: Icon, cx: f32, cy: f32, size: f32, color: u32) {
        let (src, size) = icon.fit(size.round());
        self.masked(
            src,
            (cx - size / 2.).round(),
            (cy - size / 2.).round(),
            size,
            size,
            color,
        );
    }

    // ------------------------------------------------------------------- text

    /// Draw `text` with its baseline at `baseline`, starting at `x`. Returns
    /// the pen advance, so callers can place trailing content.
    pub fn text(&mut self, x: f32, baseline: f32, text: &str, face: Face, color: u32) -> f32 {
        self.text_tracked(x, baseline, text, face, color, 0.)
    }

    pub fn text_tracked(
        &mut self,
        x: f32,
        baseline: f32,
        text: &str,
        face: Face,
        color: u32,
        tracking: f32,
    ) -> f32 {
        if color & 0xFF == 0 {
            return text::width_tracked(face, text, tracking);
        }
        let set = face.set();
        let baseline = baseline.round();
        let mut pen = 0.;
        for cluster in crate::clusters::clusters(text) {
            let Some(source) = text::lookup_cluster(face, cluster) else {
                continue;
            };
            match source {
                Source::Exact(g) => {
                    let (w, h) = (f32::from(set.cell_w), f32::from(set.cell_h));
                    self.draw.push(Quad::masked(
                        Tex::Font(set.page),
                        [g.1, g.2, u16::from(set.cell_w), u16::from(set.cell_h)],
                        (x + pen).round() - f32::from(set.pad),
                        baseline - f32::from(set.ascent),
                        w,
                        h,
                        color,
                    ));
                    pen += f32::from(g.3) / 64. + tracking;
                }
                Source::Fallback(g) => {
                    let k = face.px() / text::FALLBACK_PX;
                    self.draw.push(Quad::masked(
                        Tex::Font(2),
                        [g.1, g.2, 32, 32],
                        (x + pen).round() - text::FALLBACK_PAD * k,
                        baseline - text::FALLBACK_ASCENT * k,
                        text::FALLBACK_CELL * k,
                        text::FALLBACK_CELL * k,
                        color,
                    ));
                    pen += f32::from(g.3) / 64. * k + tracking;
                }
                Source::Runtime(g) => {
                    self.runtime_glyph(g, x + pen, 0., baseline, color);
                    pen += g.advance + tracking;
                }
                Source::Shaped(shaped) => {
                    for p in shaped.placements(set.size) {
                        self.runtime_glyph(p.glyph, x + pen + p.x, p.y, baseline, color);
                    }
                    pen += shaped.advance(set.size) + tracking;
                }
                Source::Blank => pen += tracking,
            }
        }
        pen - tracking.min(pen)
    }

    /// A fallback-font glyph with its pen at `pen`, raised `rise` pixels; blank
    /// for one frame when the rasterising budget is spent.
    fn runtime_glyph(&mut self, g: Runtime, pen: f32, rise: f32, baseline: f32, color: u32) {
        if let Some(p) = glyph_cache::place(g).filter(|p| p.src[2] > 0) {
            self.draw.push(Quad::masked(
                Tex::Glyphs,
                p.src,
                pen.round() + f32::from(p.left),
                baseline - (rise.round() + f32::from(p.top)),
                f32::from(p.src[2]),
                f32::from(p.src[3]),
                color,
            ));
        }
    }

    pub fn text_right(&mut self, right: f32, baseline: f32, text: &str, face: Face, color: u32) {
        let w = text::width(face, text);
        self.text(right - w, baseline, text, face, color);
    }

    pub fn text_center(&mut self, cx: f32, baseline: f32, text: &str, face: Face, color: u32) {
        let w = text::width(face, text);
        self.text(cx - w / 2., baseline, text, face, color);
    }

    pub fn text_center_tracked(
        &mut self,
        cx: f32,
        baseline: f32,
        text: &str,
        face: Face,
        color: u32,
        tracking: f32,
    ) {
        let w = text::width_tracked(face, text, tracking);
        self.text_tracked(cx - w / 2., baseline, text, face, color, tracking);
    }

    /// Text vertically centred on `cy`, truncated to `max_width`.
    pub fn text_mid(
        &mut self,
        x: f32,
        cy: f32,
        max_width: f32,
        text: &str,
        face: Face,
        color: u32,
    ) {
        let shown = text::fit(face, text, max_width);
        self.text(x, cy + face.mid_offset(), &shown, face, color);
    }

    pub fn text_mid_right(&mut self, right: f32, cy: f32, text: &str, face: Face, color: u32) {
        self.text_right(right, cy + face.mid_offset(), text, face, color);
    }

    pub fn text_mid_center(&mut self, cx: f32, cy: f32, text: &str, face: Face, color: u32) {
        self.text_center(cx, cy + face.mid_offset(), text, face, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_advances_every_frame_and_wraps_without_blinking() {
        let mut canvas = Canvas::new();
        let mut last: Option<(f32, f32)> = None;
        for frame in 0..=100 {
            canvas.draw.clear();
            canvas.spinner(
                240.,
                170.,
                30.,
                0xffff_ffff,
                0x3333_33ff,
                frame as f32 / 100.,
            );
            assert_eq!(canvas.draw.len(), 2);
            let arc = &canvas.draw[1];
            let [x, y] = arc.warp.map_or([arc.x, arc.y], |w| w.corners[0]);
            if let Some((px, py)) = last {
                let step = (x - px).hypot(y - py);
                assert!((2.6..2.7).contains(&step), "frame {frame}: {step}");
            }
            last = Some((x, y));
        }
    }

    #[test]
    fn rounded_rectangles_do_not_overlap_so_glass_blends_once() {
        let mut c = Canvas::new();
        c.rrect(10., 20., 100., 40., 12., 0xFFFFFF30);
        let pieces: Vec<_> = c.draw.iter().map(|q| (q.x, q.y, q.w, q.h)).collect();
        for (i, a) in pieces.iter().enumerate() {
            for b in &pieces[i + 1..] {
                let overlap_x = a.0 < b.0 + b.2 && b.0 < a.0 + a.2;
                let overlap_y = a.1 < b.1 + b.3 && b.1 < a.1 + a.3;
                assert!(!(overlap_x && overlap_y), "{a:?} overlaps {b:?}");
            }
        }
        let area: f32 = pieces.iter().map(|p| p.2 * p.3).sum();
        assert_eq!(area, 100. * 40.);
    }

    #[test]
    fn corners_snapped_past_half_the_box_do_not_overlap() {
        // The table has no 27 or 31 px corner. They snap to 28 and 32, more than half of a box
        // 54 or 62 px across (55, 63), where the corners overlapped and a translucent colour
        // showed a darker cross through the middle. The shapes keep their 28 and 32 px corners.
        let boxes = [
            (54., 54., 27.),
            (55., 55., 27.),
            (62., 62., 31.),
            (63., 63., 31.),
            (120., 54., 27.),
            (54., 120., 27.),
        ];
        for (w, h, r) in boxes {
            let mut fill = Canvas::new();
            fill.rrect(10., 20., w, h, r, 0xFFFFFF30);
            let mut outline = Canvas::new();
            outline.rrect_outline(10., 20., w, h, r, 2., 0xFFFFFF30);
            for c in [&fill, &outline] {
                let pieces: Vec<_> = c.draw.iter().map(|q| (q.x, q.y, q.w, q.h)).collect();
                for (i, a) in pieces.iter().enumerate() {
                    for b in &pieces[i + 1..] {
                        let overlap_x = a.0 < b.0 + b.2 && b.0 < a.0 + a.2;
                        let overlap_y = a.1 < b.1 + b.3 && b.1 < a.1 + a.3;
                        assert!(!(overlap_x && overlap_y), "{w}x{h}: {a:?} overlaps {b:?}");
                    }
                }
                let top_left = c.draw.iter().find(|q| q.x == 10. && q.y == 20.);
                assert_eq!(top_left.map(|q| (q.w, q.h)), Some((r + 1., r + 1.)));
            }
            let area: f32 = fill.draw.iter().map(|q| q.w * q.h).sum();
            assert_eq!(area, w * h, "{w}x{h}");
        }
    }

    #[test]
    fn pills_and_discs_use_exact_corners() {
        let mut c = Canvas::new();
        c.rrect(0., 0., 60., 28., 14., 0xFFFFFFFF);
        assert!(c.draw.iter().all(|q| q.h <= 28. && q.w <= 60.));
        let before = c.draw.len();
        c.disc(100., 100., 20., 0xFFFFFFFF);
        assert!(c.draw.len() > before);
        assert!(c
            .draw
            .iter()
            .skip(before)
            .all(|q| q.x >= 80. && q.x + q.w <= 120.));
    }

    #[test]
    fn text_is_pixel_aligned_and_tracking_widens_it() {
        let mut c = Canvas::new();
        let plain = c.text(10.3, 40.6, "Songs", Face::R15, 0xFFFFFFFF);
        assert!(c
            .draw
            .iter()
            .all(|q| q.x.fract() == 0. && q.y.fract() == 0.));
        let tracked = c.text_tracked(10., 40., "SONGS", Face::S10, 0xFFFFFFFF, 1.5);
        assert!(plain > 0. && tracked > text::width(Face::S10, "SONGS"));
        let n = c.draw.len();
        c.text(0., 0., "x", Face::R15, 0xFFFFFF00);
        assert_eq!(c.draw.len(), n, "invisible text draws nothing");
    }

    /// The sprite an icon asked for at `size` is drawn from, and the size it ends up drawn at.
    fn icon_drawn(icon: Icon, size: f32) -> ([u16; 4], f32) {
        let mut c = Canvas::new();
        c.icon(icon, 100., 100., size, 0xFFFFFFFF);
        let q = c.draw.last().expect("an icon quad");
        assert_eq!(q.w, q.h, "icons are square");
        (q.src, q.w)
    }

    #[test]
    fn an_icon_near_a_sprites_size_is_drawn_at_exactly_that_size() {
        // Now Playing's empty cover (176 px tile: 60), the album page's (180: 61), a playlist's
        // empty mosaic (47) and the skins' 68 px note: within a tenth of a sprite, so drawn 1:1.
        for (asked, sprite, edge) in [
            (60., mask::NOTE_64, 64.),
            (61., mask::NOTE_64, 64.),
            (68., mask::NOTE_64, 64.),
            (47., mask::NOTE_48, 48.),
            (44., mask::NOTE_40, 40.), // as far from 48: a tie goes to the smaller
            (45., mask::NOTE_48, 48.),
            (39., mask::NOTE_40, 40.),
            (35., mask::NOTE_36, 36.),
            (80., mask::NOTE_80, 80.),
        ] {
            assert_eq!(
                icon_drawn(Icon::Note, asked),
                (sprite, edge),
                "note at {asked}"
            );
        }
        assert_eq!(icon_drawn(Icon::Book, 61.), (mask::BOOK_64, 64.));
        assert_eq!(icon_drawn(Icon::HeartOn, 52.), (mask::HEART_ON_48, 48.));
        assert_eq!(icon_drawn(Icon::Bolt, 40.), (mask::BOLT_40, 40.));
        assert_eq!(icon_drawn(Icon::Warning, 36.), (mask::WARNING_36, 36.));
        assert_eq!(icon_drawn(Icon::Info, 36.), (mask::INFO_36, 36.));
    }

    #[test]
    fn a_size_between_sprites_never_stretches_one_up() {
        // 56 is further than a tenth from 48 and 64: the 64 px one, resampled down.
        assert_eq!(icon_drawn(Icon::Note, 56.), (mask::NOTE_64, 56.));
        // Past the biggest sprite there is nothing bigger to use.
        assert_eq!(icon_drawn(Icon::Note, 120.), (mask::NOTE_80, 120.));
        // The transport icons already had a bigger sprite; an icon without one keeps its own.
        assert_eq!(icon_drawn(Icon::Play, 48.), (mask::PLAY_L, 48.));
        assert_eq!(icon_drawn(Icon::Search, 40.), (mask::SEARCH, 40.));
    }

    #[test]
    fn sizes_up_to_the_grid_draw_as_asked() {
        // Smaller than 32 px is a downscale, which the icons always did: unchanged.
        for asked in [11., 14., 20., 24., 30., 32.] {
            assert_eq!(icon_drawn(Icon::Note, asked), (mask::NOTE, asked));
        }
    }

    #[test]
    fn the_icons_the_ui_draws_big_are_drawn_from_a_sprite_of_their_own_size() {
        // The empty-cover tile on Now Playing and the album page, a playlist's empty mosaic, the
        // Favorites tile, the charging bolt: none of them is resampled.
        let mut c = Canvas::new();
        crate::components::placeholder(&mut c, 26., 46., 176., 15., 0);
        crate::components::placeholder(&mut c, 266., 58., 180., 8., 0);
        crate::components::icon_tile(&mut c, 24., 44., 104., 11., 0xFF5A7AFF, Icon::HeartOn, 52.);
        crate::components::icon_tile(&mut c, 24., 44., 104., 11., 0xA07BFFFF, Icon::Note, 47.);
        c.icon(Icon::Bolt, 240., 160., 40., 0xFFFFFFFF);
        let icons: Vec<_> = c
            .draw
            .iter()
            .filter(|q| q.tex == Tex::Mask && q.src[2] == q.src[3] && q.src[2] > 32)
            .collect();
        assert_eq!(icons.len(), 5, "the five large icons");
        for q in icons {
            assert_eq!(
                q.w,
                f32::from(q.src[2]),
                "a {} px sprite drawn at {} px",
                q.src[2],
                q.w
            );
        }
    }
}
