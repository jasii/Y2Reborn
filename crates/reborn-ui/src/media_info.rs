//! The Info screen of a Plex or Jellyfin movie, show or episode (hold Select on it in a list,
//! Cover View, a recent row or search results): the poster, title, facts, badges, ratings and
//! the Play (or Seasons) actions on top; genres, the overview, people and the show's or
//! episode's place below, scrolled by the wheel once past the actions.
//!
//! The screen's rows are its actions and then one stop per line the body can scroll, so the
//! wheel moves through both and every detent past the actions moves the text one line.
//! Details are fetched off the UI thread (`Effect::MediaInfo`) and kept for the session.

use crate::canvas::Canvas;
use crate::navidrome_browse::Load;
use crate::text::{self, Face};
use crate::theme::color;
use crate::{components, Effect, Item, RowKind, Screen, Ui};
use reborn_core::media_info::{join_present, MediaDetails};
use reborn_core::video_cast::{MediaItem, MediaKind};
use reborn_core::video_player::VideoService;
use reborn_core::AppModel;
use std::collections::HashMap;

/// The details asked for this session, by `px:<id>` or `jf:<id>`.
#[derive(Default)]
pub struct InfoState {
    pub details: HashMap<String, Load<MediaDetails>>,
}

/// A body line scrolled one detent at a time.
const SCROLL_KEY: &str = "mi_scroll";
/// The Try Again button of details that could not be read.
const RETRY_KEY: &str = "mi_retry";

// The layout on the 480 x 360 screen.
pub(crate) const POSTER: (f32, f32, f32, f32) = (16., 46., 96., 144.);
const COL_X: f32 = 126.;
const COL_W: f32 = 336.;
const BUTTON_Y: f32 = 160.;
const BUTTON_H: f32 = 30.;
pub(crate) const BODY_TOP: f32 = 202.;
pub(crate) const LINE_H: f32 = 19.;
pub(crate) const BODY_LINES: usize = 7;
/// The overview is cut to this many lines: the people and the place below it stay in reach.
const OVERVIEW_LINES: usize = 3;
pub(crate) const BODY_X: f32 = 20.;
pub(crate) const BODY_W: f32 = 432.;

/// Which item the screen shows: its service, id, whether it is a show, and its title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub service: VideoService,
    pub id: String,
    pub show: bool,
    pub title: String,
}

impl Target {
    fn cache_key(&self) -> String {
        cache_key(self.service, &self.id)
    }

    /// `px:s:<id>\u{1f}<title>`: the screen's filter.
    fn filter(&self) -> String {
        let svc = match self.service {
            VideoService::Plex => "px",
            VideoService::Jellyfin => "jf",
        };
        let kind = if self.show { "s" } else { "v" };
        format!("{svc}:{kind}:{}\u{1f}{}", self.id, self.title)
    }

    fn from_filter(filter: &str) -> Option<Self> {
        let (head, title) = filter.split_once('\u{1f}').unwrap_or((filter, ""));
        let (svc, rest) = head.split_once(':')?;
        let (kind, id) = rest.split_once(':')?;
        let service = match svc {
            "px" => VideoService::Plex,
            "jf" => VideoService::Jellyfin,
            _ => return None,
        };
        Some(Self {
            service,
            id: id.to_owned(),
            show: kind == "s",
            title: title.to_owned(),
        })
    }
}

/// The session cache key of an item's details.
pub fn cache_key(service: VideoService, id: &str) -> String {
    match service {
        VideoService::Plex => format!("px:{id}"),
        VideoService::Jellyfin => format!("jf:{id}"),
    }
}

/// The item a list row opens, when it is a movie, show or episode.
fn target_of(ui: &Ui, key: &str) -> Option<Target> {
    let split = |rest: &str| -> (String, String) {
        let (id, title) = rest.split_once('\u{1f}').unwrap_or((rest, ""));
        (id.to_owned(), title.to_owned())
    };
    let (service, (id, title), show) = if let Some(rest) = key.strip_prefix("px_item:") {
        (VideoService::Plex, split(rest), false)
    } else if let Some(rest) = key.strip_prefix("px_children:") {
        let (id, title) = split(rest);
        // A season opens its episodes: no Info screen of its own.
        let kind = match ui.plex.items.get(&id) {
            Some(Load::Ready(item)) => item.kind,
            _ => None,
        };
        if kind != Some(MediaKind::Series) {
            return None;
        }
        (VideoService::Plex, (id, title), true)
    } else if let Some(rest) = key.strip_prefix("jf_item:") {
        (VideoService::Jellyfin, split(rest), false)
    } else {
        let rest = key.strip_prefix("jf_series:")?;
        (VideoService::Jellyfin, split(rest), true)
    };
    Some(Target {
        service,
        id,
        show,
        title,
    })
}

impl Ui {
    /// Hold Select on a movie, show or episode: its Info screen, the details asked for unless
    /// this session has them. `None`: the focused row is not one.
    pub(crate) fn open_media_info(&mut self, m: &mut AppModel, row_key: &str) -> Option<Effect> {
        // Library pages keep a single copy of each row. Remember just the
        // selected item for Info, resume and casting once we leave the list.
        if Self::video_library(m) {
            let key = m.navigation.filter.split('\u{1f}').next()?;
            let (entries, items) = if m.screen == Screen::PlexList {
                (&self.plex.entries, &mut self.plex.items)
            } else {
                (&self.jf.entries, &mut self.jf.items)
            };
            let Load::Ready(list) = entries.get(key)? else {
                return None;
            };
            let item = list.get(m.navigation.focus)?;
            items.insert(item.id.clone(), Load::Ready(item.clone()));
        }
        let target = target_of(self, row_key)?;
        Self::go(m, Screen::MediaInfo, target.filter());
        let key = target.cache_key();
        if let Some(Load::Ready(_) | Load::Loading) = self.media_info.details.get(&key) {
            return Some(Effect::None);
        }
        self.media_info.details.insert(key, Load::Loading);
        Some(Effect::MediaInfo {
            service: target.service,
            item_id: target.id,
        })
    }

    /// Hold Select in a Plex or Jellyfin list (Cover View and recent rows too) or in search
    /// results: a movie, show or episode opens its Info screen.
    pub(crate) fn media_info_hold(
        &mut self,
        m: &mut AppModel,
        tracks: &[reborn_core::Track],
    ) -> Option<Effect> {
        let lists = matches!(
            m.screen,
            Screen::PlexList
                | Screen::PlexSearch
                | Screen::JellyfinList
                | Screen::JellyfinSearch
                | Screen::Search
        );
        if !lists || m.navigation.modal.is_some() {
            return None;
        }
        let row = self.row_at(m, tracks, m.navigation.focus)?;
        self.open_media_info(m, &row.key)
    }

    /// The details the runtime fetched.
    pub fn apply_media_info(
        &mut self,
        service: VideoService,
        id: &str,
        result: Result<MediaDetails, String>,
    ) {
        let load = match result {
            Ok(d) => Load::Ready(d),
            Err(why) => Load::Failed(why),
        };
        self.media_info.details.insert(cache_key(service, id), load);
    }

    /// Select on the Info screen: its actions do what the list's own rows do.
    pub(crate) fn media_info_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        if key == RETRY_KEY {
            let Some(target) = Target::from_filter(&m.navigation.filter) else {
                return Effect::None;
            };
            self.media_info
                .details
                .insert(target.cache_key(), Load::Loading);
            return Effect::MediaInfo {
                service: target.service,
                item_id: target.id,
            };
        }
        if key.starts_with("px_") {
            self.plex_select(m, key)
        } else if key.starts_with("jf_") {
            self.jellyfin_select(m, key)
        } else {
            Effect::None
        }
    }
}

/// What the screen shows: the target and its details as loaded.
pub(crate) struct View<'a> {
    pub target: Target,
    pub details: Option<&'a Load<MediaDetails>>,
    pub item: Option<&'a MediaItem>,
}

pub(crate) fn view<'a>(ui: &'a Ui, m: &AppModel) -> Option<View<'a>> {
    let target = Target::from_filter(&m.navigation.filter)?;
    let details = ui.media_info.details.get(&target.cache_key());
    let items = match target.service {
        VideoService::Plex => &ui.plex.items,
        VideoService::Jellyfin => &ui.jf.items,
    };
    let item = match items.get(&target.id) {
        Some(Load::Ready(item)) => Some(item),
        _ => None,
    };
    Some(View {
        target,
        details,
        item,
    })
}

/// The actions: Resume and Play for a video, Seasons for a show.
fn actions(v: &View) -> Vec<Item> {
    let t = &v.target;
    let px = t.service == VideoService::Plex;
    if t.show {
        let key = if px {
            format!("px_children:{}\u{1f}{}", t.id, t.title)
        } else {
            format!("jf_series:{}\u{1f}{}", t.id, t.title)
        };
        return vec![Item::new("Seasons", key).with_kind(RowKind::Chevron)];
    }
    // Without its details the item is not offered for play: try them again first.
    if matches!(v.details, Some(Load::Failed(_))) {
        return vec![Item::new("Try Again", RETRY_KEY)];
    }
    let prefix = if px { "px" } else { "jf" };
    let mut out = Vec::new();
    if let Some(item) = v.item.filter(|i| i.resume_ticks > 0) {
        let label = format!("Resume {}", item.resume_clock());
        out.push(Item::new(label, format!("{prefix}_resume:{}", t.id)));
    }
    let play = if out.is_empty() { "Play" } else { "From Start" };
    out.push(Item::new(play, format!("{prefix}_play:{}", t.id)));
    out.push(Item::new("Play On", format!("{prefix}_targets")));
    out
}

/// One line of the body.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub text: String,
    pub face: Face,
    pub color: u32,
}

fn wrapped(out: &mut Vec<Line>, text: &str, face: Face, color: u32) {
    wrapped_to(out, text, (face, color), 60);
}

fn wrapped_to(out: &mut Vec<Line>, text: &str, (face, color): (Face, u32), most: usize) {
    for paragraph in text.lines().filter(|p| !p.trim().is_empty()) {
        for line in text::wrap(face, paragraph, BODY_W, most) {
            out.push(Line {
                text: line,
                face,
                color,
            });
        }
    }
}

fn labelled(out: &mut Vec<Line>, label: &str, value: &str) {
    if !value.is_empty() {
        wrapped(out, &format!("{label}: {value}"), Face::R13, color::MUTED);
    }
}

/// The body's lines, wrapped to its width.
pub(crate) fn body_lines(v: &View) -> Vec<Line> {
    let mut out = Vec::new();
    let d = match v.details {
        None | Some(Load::Loading) => {
            wrapped(&mut out, "Loading details…", Face::R15, color::MUTED);
            return out;
        }
        Some(Load::Failed(why)) => {
            wrapped(
                &mut out,
                &format!("Couldn't load details. {why}"),
                Face::R13,
                color::MUTED,
            );
            return out;
        }
        Some(Load::Ready(d)) => d,
    };
    let place = if d.kind == Some(MediaKind::Episode) {
        let aired = if d.air_date.is_empty() {
            String::new()
        } else {
            format!("Aired {}", d.air_date)
        };
        join_present(&[d.show.clone(), d.episode_label(), aired])
    } else {
        let count = |n: Option<u32>, one: &str, many: &str| match n {
            Some(1) => format!("1 {one}"),
            Some(n) => format!("{n} {many}"),
            None => String::new(),
        };
        join_present(&[
            count(d.seasons, "Season", "Seasons"),
            count(d.episodes, "Episode", "Episodes"),
        ])
    };
    if !place.is_empty() {
        wrapped(&mut out, &place, Face::S13, color::TEXT);
    }
    if !d.genres.is_empty() {
        wrapped(&mut out, &d.genres.join(", "), Face::S13, color::TEXT);
    }
    let overview = (Face::R13, color::TEXT);
    wrapped_to(&mut out, &d.overview, overview, OVERVIEW_LINES);
    let directing = if d.directors.len() > 1 {
        "Directors"
    } else {
        "Director"
    };
    labelled(&mut out, directing, &d.directors.join(", "));
    labelled(&mut out, "Studio", &d.studio);
    labelled(&mut out, "Cast", &d.cast.join(", "));
    if out.is_empty() {
        wrapped(&mut out, "No description.", Face::R13, color::MUTED);
    }
    out
}

/// The screen's rows: the actions, then a stop per line the body scrolls by.
pub(crate) fn rows(ui: &Ui, m: &AppModel) -> Vec<Item> {
    let Some(v) = view(ui, m) else {
        return vec![Item::new("Back", "back")];
    };
    let mut rows = actions(&v);
    let stops = body_lines(&v).len().saturating_sub(BODY_LINES);
    rows.extend((0..stops).map(|_| Item::new("", SCROLL_KEY)));
    rows
}

/// The first body line shown for the focused row.
pub(crate) fn first_line(focus: usize, actions: usize) -> usize {
    focus.saturating_sub(actions.saturating_sub(1))
}

fn poster(c: &mut Canvas, ui: &Ui, t: &Target) {
    let (x, y, w, h) = POSTER;
    let (key, address) =
        ui.scoped_poster(crate::views_video_cast::poster_address(t.service, &t.id));
    if ui.thumb_resident(key) {
        c.draw.push(reborn_graphics::Quad {
            tex: reborn_graphics::Tex::Thumb(key),
            ..reborn_graphics::Quad::rect(x, y, w, h, color::TEXT)
        });
        return;
    }
    ui.want_logo(key, &address);
    c.rrect(x, y, w, h, 6., 0xFFFFFF18);
}

/// The badges as small pills from `x`; where the row ends.
fn badges(c: &mut Canvas, list: &[String], x: f32, y: f32) {
    let mut x = x;
    for badge in list {
        let w = text::width(Face::S10, badge) + 12.;
        if x + w > COL_X + COL_W {
            break;
        }
        c.rrect(x, y, w, 18., 4., color::GLASS);
        c.text_mid(x + 6., y + 9., w, badge, Face::S10, color::TEXT);
        x += w + 6.;
    }
}

/// The header: title, facts, badges, ratings and the action buttons.
fn header(c: &mut Canvas, v: &View, focus: Option<usize>, accent: u32) {
    let d = match v.details {
        Some(Load::Ready(d)) => Some(d),
        _ => None,
    };
    let title = d.map_or(v.target.title.as_str(), |d| d.title.as_str());
    let mut y = 56.;
    for line in text::wrap(Face::S17, title, COL_W, 2) {
        c.text_mid(COL_X, y, COL_W, &line, Face::S17, color::TEXT);
        y += 22.;
    }
    if let Some(d) = d {
        let facts = d.facts_line();
        if !facts.is_empty() {
            c.text_mid(COL_X, y + 2., COL_W, &facts, Face::R13, color::MUTED);
            y += 20.;
        }
        if !d.badges.is_empty() && y < 128. {
            badges(c, &d.badges, COL_X, y - 4.);
            y += 22.;
        }
        if !d.ratings.is_empty() && y < 146. {
            let ratings = d.ratings.join("   ");
            c.text_mid(COL_X, y + 2., COL_W, &ratings, Face::S13, accent);
        }
    }
    let mut x = COL_X;
    let buttons = actions(v);
    for (i, action) in buttons.iter().enumerate() {
        let w = if buttons.len() == 3 {
            [COL_W - 212., 104., 88.][i]
        } else {
            (text::width(Face::S13, &action.label) + 32.).clamp(96., (COL_W - 10.) / 2.)
        };
        let focused = focus == Some(i);
        components::button(
            c,
            x,
            BUTTON_Y,
            w,
            BUTTON_H,
            &action.label,
            Face::S13,
            focused,
        );
        x += w + 10.;
    }
}

/// The Info screen on the 480 x 360 panel.
pub(crate) fn draw(c: &mut Canvas, ui: &Ui, m: &AppModel, interactive: bool) {
    components::status_bar(c, ui, m, "Info", true);
    let Some(v) = view(ui, m) else {
        return;
    };
    let actions = actions(&v).len();
    let focus = m.navigation.focus;
    poster(c, ui, &v.target);
    let shown = (interactive && focus < actions).then_some(focus);
    header(c, &v, shown, ui.accent());
    c.rect(BODY_X, BODY_TOP - 6., BODY_W, 1., color::RULE);
    let lines = body_lines(&v);
    let first = first_line(focus, actions).min(lines.len().saturating_sub(BODY_LINES));
    for (i, line) in lines.iter().skip(first).take(BODY_LINES).enumerate() {
        let cy = BODY_TOP + LINE_H * (i as f32 + 0.5);
        c.text_mid(BODY_X, cy, BODY_W, &line.text, line.face, line.color);
    }
    if lines.len() > BODY_LINES {
        let height = LINE_H * BODY_LINES as f32;
        let accent = ui.accent();
        components::scroll_rail(c, BODY_TOP, height, first, lines.len(), BODY_LINES, accent);
    }
}

#[cfg(test)]
#[path = "media_info_tests.rs"]
mod tests;
