//! 冊の一覧画面（設計 p0-3a・§3 の 1、#1）。
//!
//! 索引 DB の冊を表紙グリッドで出し、選んで開く。行は自前の配置（`Layout`）で仮想化し、見えている行の
//! 表紙だけを DB から読んでテクスチャにする（上限 [`MAX_TEXTURES`] 枚、古い物から捨てる）。
//! 表紙が無い冊があれば、裏スレッドで `Index::generate_covers` を回し、できた分から出す。
//! 壊れた冊は×印・赤字で出し、開こうとすると理由を状態欄に出す（設計 A-6）。
//!
//! 並びは索引の順（フォルダごと・その中は題名の自然順）。フォルダごとにフォルダ名の見出しを付けて
//! 1 かたまりにし（1 冊だけのフォルダにも付ける）、次のかたまりは新しい行から始める（[`segments`]）。
//!
//! 選んだ冊（Ctrl / Shift で複数）は、ごみ箱へ送る・別のフォルダへ移すことができる（[`edit`]）。
//! 表紙をつかんでフォルダの見出しへ落としても移せる。フォルダの名前も変えられる（F2・見出しの右クリック）。

mod edit;

pub(crate) use edit::confirm_trash;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::index::{BookRow, Index, Status};

/// 1 マスの幅（表紙 + 余白）。
pub const CELL_W: f32 = 200.0;
/// 1 マスの高さ（表紙 + 題名 2 行 + 頁数。題名が 2 行でも頁数と重ならない高さ）。
pub const CELL_H: f32 = 320.0;
/// マスの中の表紙の枠（設計の表紙上限 240×340 を縮めて出す）。
const THUMB: egui::Vec2 = egui::vec2(180.0, 240.0);
/// 表紙テクスチャを持つ上限（設計 p0-3a の LRU 300 枚）。
pub const MAX_TEXTURES: usize = 300;
/// 1 フレームに DB から読んで復号する表紙の数（残りは次フレーム）。
const COVERS_PER_FRAME: usize = 24;
/// 裏で表紙を作っている間、「まだ無い」表紙を DB に問い直す間隔。
const RECHECK: Duration = Duration::from_millis(500);

/// 題名に使う行数の上限。
const TITLE_ROWS: usize = 2;

/// 表紙を運んでいるとき、一覧の上下の端からこの距離に入ると送る。1 フレームに `CARRY_SCROLL` 点。
const CARRY_EDGE: f32 = 48.0;
const CARRY_SCROLL: f32 = 18.0;

/// フォルダの見出し（または区切り線）の高さ。
pub const HEADER_H: f32 = 34.0;

/// 窓幅に入る列数（最小 1）。
#[must_use]
pub fn grid_columns(width: f32) -> usize {
    ((width / CELL_W).floor() as usize).max(1)
}

/// 選択の移動。`dx` は左右（±1。かたまりをまたぐ）、`dy` は上下の行数（同じ列へ。短い行では右端）。
/// 端で止まる。`rows` はマスの行（各行に入る冊の番号の範囲）。
#[must_use]
pub fn move_selection(sel: usize, dx: isize, dy: isize, rows: &[Range<usize>]) -> usize {
    let Some(last) = rows.last() else {
        return 0;
    };
    let count = last.end;
    let mut sel = sel.min(count - 1);
    if dy != 0 {
        let r = rows.partition_point(|row| row.end <= sel);
        let col = sel - rows[r].start;
        let t = r.saturating_add_signed(dy).min(rows.len() - 1);
        if t != r {
            sel = rows[t].start + col.min(rows[t].len() - 1);
        }
    }
    sel.saturating_add_signed(dx).min(count - 1)
}

/// 一覧の 1 かたまり（1 つのフォルダの冊）。`label` が空なら見出しなし（`root` 直下の冊）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// 見出しに出すフォルダ（`root` からの相対。`root` が無ければ全体）
    pub label: String,
    /// 入っている冊の番号（一覧の順）
    pub range: Range<usize>,
}

/// 一覧の順に並んだ冊のパスを、フォルダごとのかたまりに分ける。
///
/// どのフォルダにもそのフォルダ名の見出しを付ける（1 冊だけのフォルダにも。見出しが無いと、どの
/// フォルダにも入っていないように見える）。`root` 直下の冊だけは見出しが空になる。
#[must_use]
pub fn segments(paths: &[&Path], root: Option<&Path>) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut start = 0;
    while start < paths.len() {
        let dir = paths[start].parent();
        let len = paths[start..]
            .iter()
            .take_while(|p| p.parent() == dir)
            .count();
        let end = start + len;
        out.push(Segment {
            label: dir.map_or_else(String::new, |d| dir_label(d, root)),
            range: start..end,
        });
        start = end;
    }
    out
}

/// ファイルの大きさの表示（1024 刻み。3 桁くらいに収める: `980 KB` / `12.3 MB` / `123 MB` / `1.23 GB`）。
#[must_use]
pub fn format_size(bytes: i64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes.max(0) as f64;
    let (value, unit) = if b < KB * KB {
        return format!("{:.0} KB", (b / KB).ceil());
    } else if b < KB * KB * KB {
        (b / (KB * KB), "MB")
    } else {
        (b / (KB * KB * KB), "GB")
    };
    if value < 10.0 {
        format!("{value:.2} {unit}")
    } else if value < 100.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

/// `dir` の見出し。`root` の下なら相対パス（`root` そのものは空）、そうでなければ全体。
fn dir_label(dir: &Path, root: Option<&Path>) -> String {
    let Some(root) = root else {
        return dir.display().to_string();
    };
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let mut rest = dir.components();
    for r in root.components() {
        match rest.next() {
            Some(c) if c.as_os_str().eq_ignore_ascii_case(r.as_os_str()) => {}
            _ => return dir.display().to_string(),
        }
    }
    rest.as_path().display().to_string()
}

/// かたまりを窓の列数で行に割った配置。
#[derive(Default)]
struct Layout {
    cols: usize,
    /// 見出し（上端の位置・かたまりの番号）
    headers: Vec<(f32, usize)>,
    /// マスの行（冊の番号の範囲）と、その上端の位置
    rows: Vec<Range<usize>>,
    row_tops: Vec<f32>,
    height: f32,
}

impl Layout {
    fn new(segments: &[Segment], cols: usize) -> Layout {
        let mut lay = Layout {
            cols,
            ..Layout::default()
        };
        let mut y = 0.0;
        for (si, seg) in segments.iter().enumerate() {
            // 先頭の見出しなしのかたまりには区切りも要らない
            if si > 0 || !seg.label.is_empty() {
                lay.headers.push((y, si));
                y += HEADER_H;
            }
            let mut start = seg.range.start;
            while start < seg.range.end {
                let end = (start + cols).min(seg.range.end);
                lay.rows.push(start..end);
                lay.row_tops.push(y);
                y += CELL_H;
                start = end;
            }
        }
        lay.height = y;
        lay
    }

    /// `sel` の冊を見せるのに要る縦の範囲（かたまりの先頭の行なら見出しも入れる）。
    fn span_of(&self, sel: usize) -> (f32, f32) {
        let r = self.rows.partition_point(|row| row.end <= sel);
        let Some(&top) = self.row_tops.get(r) else {
            return (0.0, 0.0);
        };
        let headed = self
            .headers
            .iter()
            .any(|(y, _)| (y + HEADER_H - top).abs() < 0.5);
        (if headed { top - HEADER_H } else { top }, top + CELL_H)
    }
}

/// 一覧で起きたこと。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// この冊を開く
    Open(BookRow),
    /// 窓を閉じる
    Close,
}

enum CoverTex {
    Ready(egui::TextureHandle),
    /// DB にまだ無い（作成中かもしれない）。`at` に確かめた
    Missing {
        at: Instant,
    },
    /// 作れなかった / 読めなかった
    Failed,
}

pub struct Library {
    db: PathBuf,
    root: Option<PathBuf>,
    index: Option<Index>,
    rows: Vec<BookRow>,
    segments: Vec<Segment>,
    layout: Layout,
    selected: usize,
    /// 複数選択（冊の番号）。空なら `selected` の 1 冊が操作の対象
    marked: BTreeSet<usize>,
    /// Shift で範囲を伸ばす起点
    anchor: usize,
    /// 出している確認・移動先の選択
    dialog: Option<edit::Dialog>,
    /// 表紙をつかんで運んでいる最中（フォルダの見出しへ落とすと移す）
    carrying: bool,
    /// 新しいフォルダを作る場所で、空のフォルダを消す上限（`root`。無ければ冊に共通する先頭のフォルダ）
    base: Option<PathBuf>,
    /// ごみ箱へ送る処理（試験では差し替える）
    trash: fn(&Path) -> Result<(), String>,
    /// 操作の結果（失敗は `status` に赤字で出す）
    info: Option<String>,
    covers: HashMap<i64, CoverTex>,
    /// テクスチャを作った順（古い物から捨てる）
    lru: VecDeque<i64>,
    status: Option<String>,
    /// 裏で表紙を作っている間 true
    thumbs_running: Arc<AtomicBool>,
    /// 前フレームのスクロール位置と見えている高さ（キーで選択を動かしたとき見える所へ送る）
    scroll: (f32, f32),
    scroll_to_selected: bool,
    /// 前フレームで見えていて、表紙をまだ出せていない（読み待ち・作成待ちの）マスの数
    covers_pending: usize,
}

impl Library {
    /// 索引 DB から一覧を読む。`root` があればその下だけ。
    pub fn open(db: &Path, root: Option<&Path>) -> anyhow::Result<Self> {
        let index = Index::open(db)?;
        let rows = match root {
            Some(root) => index.books_under(root)?,
            None => index.books()?,
        };
        let paths: Vec<&Path> = rows.iter().map(|r| r.path.as_path()).collect();
        let segments = segments(&paths, root);
        let base = match root {
            Some(root) => std::path::absolute(root).ok(),
            None => crate::fileops::common_dir(paths.iter().filter_map(|p| p.parent())),
        };
        Ok(Self {
            segments,
            marked: BTreeSet::new(),
            anchor: 0,
            dialog: None,
            carrying: false,
            base,
            trash: crate::fileops::trash,
            info: None,
            layout: Layout::default(),
            db: db.to_path_buf(),
            root: root.map(Path::to_path_buf),
            index: Some(index),
            rows,
            selected: 0,
            covers: HashMap::new(),
            lru: VecDeque::new(),
            status: None,
            thumbs_running: Arc::new(AtomicBool::new(false)),
            scroll: (0.0, 0.0),
            scroll_to_selected: false,
            covers_pending: 0,
        })
    }

    /// 表紙が無い冊の表紙を裏スレッドで作り始める（一覧の順 = 上から）。
    pub fn spawn_cover_generation(&self) {
        if self.thumbs_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let (db, root, running) = (
            self.db.clone(),
            self.root.clone(),
            self.thumbs_running.clone(),
        );
        std::thread::spawn(move || {
            let result =
                Index::open(&db).and_then(|mut index| index.generate_covers(root.as_deref(), None));
            match result {
                Ok(r) => eprintln!(
                    "covers\tgenerated={} failed={} elapsed_ms={}",
                    r.generated,
                    r.failed,
                    r.elapsed.as_millis()
                ),
                Err(e) => eprintln!("covers\t表紙を作れません: {e}"),
            }
            running.store(false, Ordering::SeqCst);
        });
    }

    /// 索引 DB のパスと root（開いた冊の次冊/前冊を索引順で探すのに使う）。
    #[must_use]
    pub fn source(&self) -> (PathBuf, Option<PathBuf>) {
        (self.db.clone(), self.root.clone())
    }

    #[must_use]
    pub fn rows(&self) -> &[BookRow] {
        &self.rows
    }

    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// 前フレームで見えていたマスの表紙が出そろったか（作れなかった冊は数えない。#3 の測定用）。
    #[must_use]
    pub fn covers_settled(&self) -> bool {
        self.covers_pending == 0
    }

    /// 持っている表紙テクスチャの数。
    #[must_use]
    pub fn cover_textures(&self) -> usize {
        self.lru.len()
    }

    /// 表紙テクスチャ（もう読んであれば）。冊を開いた直後の仮表示に使う（#8）。
    #[must_use]
    pub fn cover_handle(&self, id: i64) -> Option<egui::TextureHandle> {
        match self.covers.get(&id) {
            Some(CoverTex::Ready(tex)) => Some(tex.clone()),
            _ => None,
        }
    }

    /// 操作の対象の冊の番号（複数選択があればそれ、無ければ選んでいる 1 冊）。一覧の順。
    #[must_use]
    pub fn targets(&self) -> Vec<usize> {
        if self.marked.is_empty() {
            (self.selected < self.rows.len())
                .then_some(self.selected)
                .into_iter()
                .collect()
        } else {
            self.marked.iter().copied().collect()
        }
    }

    /// ごみ箱へ送る処理を差し替える（試験で実際のごみ箱を使わないため）。
    pub fn set_trash(&mut self, trash: fn(&Path) -> Result<(), String>) {
        self.trash = trash;
    }

    /// 状態欄の文言（壊れた冊の理由など）。
    pub fn set_status(&mut self, text: impl Into<String>) {
        self.status = Some(text.into());
    }

    /// `i` だけを選ぶ（複数選択は解く）。
    fn select_only(&mut self, i: usize) {
        self.selected = i;
        self.anchor = i;
        self.marked.clear();
    }

    /// 起点から `selected` までを複数選択にする（Shift）。
    fn mark_range(&mut self) {
        let (a, b) = (
            self.anchor.min(self.selected),
            self.anchor.max(self.selected),
        );
        self.marked = (a..=b).collect();
    }

    /// クリックでの選択。Ctrl は 1 冊ずつ足す / 外す、Shift は起点からの範囲。
    fn click_select(&mut self, i: usize, modifiers: egui::Modifiers) {
        if modifiers.shift {
            self.selected = i;
            self.mark_range();
        } else if modifiers.command {
            if self.marked.is_empty() {
                self.marked.insert(self.selected);
            }
            if !self.marked.remove(&i) {
                self.marked.insert(i);
            }
            self.selected = i;
            self.anchor = i;
        } else {
            self.select_only(i);
        }
    }

    /// `si` 番目のかたまりのフォルダ。
    fn segment_dir(&self, si: usize) -> Option<PathBuf> {
        let first = self.segments.get(si)?.range.start;
        Some(self.rows.get(first)?.path.parent()?.to_path_buf())
    }

    /// `path` の冊を選んで見える所へ送る（閲覧から戻ったとき、読んでいた冊に合わせる）。
    pub fn select_path(&mut self, path: &Path) {
        if let Some(i) = self.rows.iter().position(|r| r.path == path) {
            self.select_only(i);
            self.scroll_to_selected = true;
        }
    }

    /// 1 フレーム分の描画と入力。
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let ctx = ui.ctx().clone();
        // 文字を選べるラベルはドラッグを取るので、一覧の上のドラッグを窓の移動に使えるよう選べなくする
        ui.style_mut().interaction.selectable_labels = false;
        let cols = grid_columns(ui.available_width());
        if self.layout.cols != cols {
            self.layout = Layout::new(&self.segments, cols);
        }
        // 確認・移動先の選択を出している間は、一覧はキーもクリックも受けない
        let had_dialog = self.dialog.is_some();
        let mut action = if had_dialog {
            None
        } else {
            self.handle_keys(&ctx)
        };

        let running = self.thumbs_running.load(Ordering::SeqCst);
        let mut head = format!(
            "{}  {} ファイル",
            self.root
                .as_deref()
                .map_or_else(|| "（全ルート）".to_string(), |r| r.display().to_string()),
            self.rows.len(),
        );
        if !self.marked.is_empty() {
            head.push_str(&format!(" / {} ファイルを選択中", self.marked.len()));
        }
        if running {
            head.push_str(" / 表紙を作成中…");
        }
        ui.label(head);
        if let Some(info) = &self.info {
            ui.label(info);
        }
        if let Some(status) = &self.status {
            ui.colored_label(egui::Color32::LIGHT_RED, status);
        }
        if self.rows.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label("索引にファイルがありません（`manga-viewer index <root>` を先に実行）")
            });
            return action;
        }

        // 一覧の上のドラッグは窓の移動に使うので、ドラッグでのスクロールはしない（ホイール・スクロールバーは使える）
        let mut area = egui::ScrollArea::vertical()
            .id_salt("library-grid")
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..egui::scroll_area::ScrollSource::ALL
            });
        if std::mem::take(&mut self.scroll_to_selected) {
            let (top, bottom) = self.layout.span_of(self.selected);
            let (offset, height) = self.scroll;
            if top < offset {
                area = area.vertical_scroll_offset(top);
            } else if bottom > offset + height && height > 0.0 {
                area = area.vertical_scroll_offset(bottom - height);
            }
        }
        let mut budget = COVERS_PER_FRAME;
        self.covers_pending = 0;
        let mut clicked = None;
        let mut context_on = None;
        let mut grabbed = None;
        let mut menu = None;
        let mut drop_seg = None;
        let mut rename_seg = None;
        let pointer = ctx.input(|i| i.pointer.interact_pos());
        let sense = if had_dialog {
            egui::Sense::hover()
        } else {
            egui::Sense::click_and_drag()
        };
        let out = area.show_viewport(ui, |ui, viewport| {
            ui.set_height(self.layout.height);
            let origin = ui.max_rect().min;
            let width = ui.available_width();
            // 運んでいる間、上下の端に寄せると送る（見えていない見出しへ落とせるように）
            if let (true, Some(p)) = (self.carrying, pointer) {
                let clip = ui.clip_rect();
                let dy = if p.y < clip.top() + CARRY_EDGE {
                    CARRY_SCROLL
                } else if p.y > clip.bottom() - CARRY_EDGE {
                    -CARRY_SCROLL
                } else {
                    0.0
                };
                if dy != 0.0 {
                    ui.scroll_with_delta_animation(
                        egui::vec2(0.0, dy),
                        egui::style::ScrollAnimation::none(),
                    );
                }
            }
            // 見えている行だけ描く（行の位置は見出しの分だけずれるので、配置から引く）
            let first = self
                .layout
                .row_tops
                .partition_point(|top| top + CELL_H <= viewport.top());
            for r in first..self.layout.rows.len() {
                let top = self.layout.row_tops[r];
                if top >= viewport.bottom() {
                    break;
                }
                for (c, i) in self.layout.rows[r].clone().enumerate() {
                    let rect = egui::Rect::from_min_size(
                        origin + egui::vec2(c as f32 * CELL_W, top),
                        egui::vec2(CELL_W, CELL_H),
                    );
                    let resp = ui.interact(rect, ui.scope_id().with(("cell", i)), sense);
                    if resp.clicked() {
                        clicked = Some((i, false));
                    }
                    if resp.double_clicked() {
                        clicked = Some((i, true));
                    }
                    if resp.secondary_clicked() {
                        context_on = Some(i);
                    }
                    if resp.drag_started_by(egui::PointerButton::Primary) {
                        grabbed = Some(i);
                    }
                    resp.context_menu(|ui| {
                        if ui.button("移動…").clicked() {
                            menu = Some(edit::Dialog::pick());
                            ui.close();
                        }
                        if ui.button("ごみ箱へ送る").clicked() {
                            menu = Some(edit::Dialog::Delete);
                            ui.close();
                        }
                    });
                    self.draw_cell(ui, &ctx, rect, i, &mut budget);
                }
            }
            for &(top, si) in &self.layout.headers {
                if top + HEADER_H <= viewport.top() || top >= viewport.bottom() {
                    continue;
                }
                let rect = egui::Rect::from_min_size(
                    origin + egui::vec2(0.0, top),
                    egui::vec2(width, HEADER_H),
                );
                let label = &self.segments[si].label;
                // 運んでいる冊を落とせるのは、名前のある見出しだけ
                let hot = self.carrying
                    && !label.is_empty()
                    && pointer.is_some_and(|p| rect.contains(p) && ui.clip_rect().contains(p));
                if hot {
                    drop_seg = Some(si);
                    ui.painter()
                        .rect_filled(rect, 4.0, ui.visuals().selection.bg_fill);
                }
                draw_header(ui, rect, label);
                // 名前のある見出しは、右クリックでフォルダ名を変えられる
                if !label.is_empty() && !had_dialog {
                    let id = ui.scope_id().with(("header", si));
                    ui.interact(rect, id, egui::Sense::click())
                        .context_menu(|ui| {
                            if ui.button("フォルダ名を変える…").clicked() {
                                rename_seg = Some(si);
                                ui.close();
                            }
                        });
                }
            }
        });
        self.scroll = (out.state.clamped_offset().y, out.inner_rect.height());
        if budget == 0 || running {
            ctx.request_repaint_after(if budget == 0 { Duration::ZERO } else { RECHECK });
        }
        if let Some((i, double)) = clicked {
            self.info = None;
            if double {
                self.select_only(i);
                action = action.or_else(|| self.open_selected());
            } else {
                self.click_select(i, ctx.input(|i| i.modifiers));
            }
        }
        // 選んでいない冊の上で右クリック / つかんだときは、その冊だけを対象にする
        if let Some(i) = context_on.or(grabbed)
            && !self.targets().contains(&i)
        {
            self.select_only(i);
        }
        if grabbed.is_some() {
            self.carrying = true;
        }
        if self.carrying {
            self.carry(&ctx, pointer, drop_seg);
        }
        if let Some(dialog) = menu {
            self.dialog = Some(dialog);
        }
        if let Some(si) = rename_seg {
            self.ask_rename(si);
        }
        if self.dialog.is_some() {
            self.show_dialog(ui, had_dialog);
        }
        action
    }

    /// 表紙を運んでいる間の表示と、離したときの移動。
    fn carry(&mut self, ctx: &egui::Context, pointer: Option<egui::Pos2>, drop_seg: Option<usize>) {
        if !ctx.input(|i| i.pointer.primary_down()) {
            self.carrying = false;
            if let Some(dir) = drop_seg.and_then(|si| self.segment_dir(si)) {
                self.move_targets(&dir);
            }
            return;
        }
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        ctx.request_repaint();
        let Some(pos) = pointer else { return };
        let text = match drop_seg {
            Some(si) => format!("「{}」へ移動", self.segments[si].label),
            None => format!(
                "{} ファイルを移動（フォルダの見出しへ）",
                self.targets().len()
            ),
        };
        let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("library-carry"));
        let painter = ctx.layer_painter(layer);
        let visuals = &ctx.global_style().visuals;
        let galley = painter.layout_no_wrap(
            text,
            egui::FontId::proportional(14.0),
            visuals.strong_text_color(),
        );
        let rect = egui::Rect::from_min_size(pos + egui::vec2(16.0, 16.0), galley.size());
        painter.rect_filled(
            rect.expand2(egui::vec2(8.0, 4.0)),
            6.0,
            visuals.extreme_bg_color,
        );
        painter.galley(rect.min, galley, visuals.strong_text_color());
    }

    /// 矢印で選択、Enter で開く、Esc で閉じる。
    fn handle_keys(&mut self, ctx: &egui::Context) -> Option<Action> {
        let n = self.rows.len();
        let (dx, dy, home, end, enter, esc, delete, move_key, rename, all, shift) =
            ctx.input(|i| {
                let k = |key| i.key_pressed(key);
                let page = 3;
                let plain = !i.modifiers.command && !i.modifiers.alt;
                (
                    isize::from(k(egui::Key::ArrowRight)) - isize::from(k(egui::Key::ArrowLeft)),
                    isize::from(k(egui::Key::ArrowDown)) - isize::from(k(egui::Key::ArrowUp))
                        + page
                            * (isize::from(k(egui::Key::PageDown))
                                - isize::from(k(egui::Key::PageUp))),
                    k(egui::Key::Home),
                    k(egui::Key::End),
                    k(egui::Key::Enter),
                    k(egui::Key::Escape),
                    k(egui::Key::Delete),
                    plain && k(egui::Key::M),
                    k(egui::Key::F2),
                    i.modifiers.command && k(egui::Key::A),
                    i.modifiers.shift,
                )
            });
        if esc {
            // 運んでいる最中・複数選択中の Esc は、それをやめるだけ（窓は閉じない）
            if self.carrying || !self.marked.is_empty() {
                self.carrying = false;
                self.marked.clear();
                return None;
            }
            return Some(Action::Close);
        }
        if n > 0 && delete {
            self.dialog = Some(edit::Dialog::Delete);
            return None;
        }
        if n > 0 && move_key {
            self.dialog = Some(edit::Dialog::pick());
            return None;
        }
        // F2 = 今いる冊が置いてあるフォルダの名前を変える
        if rename
            && let Some(si) = self
                .segments
                .iter()
                .position(|seg| seg.range.contains(&self.selected))
        {
            self.ask_rename(si);
            return None;
        }
        if all {
            self.marked = (0..n).collect();
        }
        let before = self.selected;
        if dx != 0 || dy != 0 {
            self.selected = move_selection(self.selected, dx, dy, &self.layout.rows);
        }
        if home {
            self.selected = 0;
        }
        if end {
            self.selected = n.saturating_sub(1);
        }
        if self.selected != before {
            self.status = None;
            self.info = None;
            self.scroll_to_selected = true;
            if shift {
                self.mark_range();
            } else {
                self.select_only(self.selected);
            }
        }
        if enter {
            return self.open_selected();
        }
        None
    }

    /// 選んでいる冊を開く。壊れていれば理由を状態欄に出して開かない。
    fn open_selected(&mut self) -> Option<Action> {
        let row = self.rows.get(self.selected)?;
        if row.status == Status::Broken {
            self.status = Some(format!(
                "開けません（{}）: {}",
                row.title,
                row.error.as_deref().unwrap_or("壊れたファイルです")
            ));
            return None;
        }
        self.status = None;
        Some(Action::Open(row.clone()))
    }

    fn draw_cell(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        rect: egui::Rect,
        i: usize,
        budget: &mut usize,
    ) {
        let row = self.rows[i].clone();
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals();
        // 複数選択中は選んだ冊を塗り、今いる冊は枠で示す
        if self.marked.contains(&i) || (self.marked.is_empty() && i == self.selected) {
            painter.rect_filled(rect.shrink(2.0), 6.0, visuals.selection.bg_fill);
        }
        if !self.marked.is_empty() && i == self.selected {
            painter.rect_stroke(
                rect.shrink(2.0),
                6.0,
                egui::Stroke::new(2.0, visuals.strong_text_color()),
                egui::StrokeKind::Inside,
            );
        }
        let thumb_rect =
            egui::Rect::from_min_size(rect.min + egui::vec2((CELL_W - THUMB.x) / 2.0, 8.0), THUMB);
        let broken = row.status == Status::Broken;
        match (broken, self.cover_texture(ctx, row.id, budget)) {
            (false, Some(tex)) => {
                let size = tex.size_vec2();
                let scale = (THUMB.x / size.x).min(THUMB.y / size.y);
                let r = egui::Rect::from_center_size(thumb_rect.center(), size * scale);
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                painter.image(tex.id(), r, uv, egui::Color32::WHITE);
            }
            _ => {
                if !broken && !matches!(self.covers.get(&row.id), Some(CoverTex::Failed)) {
                    self.covers_pending += 1;
                }
                painter.rect_filled(thumb_rect, 4.0, egui::Color32::from_gray(48));
                if broken {
                    painter.text(
                        thumb_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "×",
                        egui::FontId::proportional(64.0),
                        egui::Color32::LIGHT_RED,
                    );
                }
            }
        }
        // 題名は表紙の次に目で探す所なので、地の文より濃い色で出す
        let color = if broken {
            egui::Color32::LIGHT_RED
        } else {
            visuals.strong_text_color()
        };
        let text_top = thumb_rect.bottom() + 6.0;
        // 題名は 2 行まで。入りきらない分は行の途中で切らず、2 行目の末尾を「…」にする
        let mut job = egui::text::LayoutJob::simple(
            row.title.clone(),
            egui::FontId::proportional(14.0),
            color,
            CELL_W - 16.0,
        );
        job.wrap.max_rows = TITLE_ROWS;
        job.wrap.break_anywhere = true;
        let galley = ui.painter().layout_job(job);
        painter.galley(egui::pos2(rect.left() + 8.0, text_top), galley, color);
        let pages = if broken {
            "壊れたファイル".to_string()
        } else {
            format!("{} ページ", row.page_count)
        };
        painter.text(
            egui::pos2(rect.left() + 8.0, rect.bottom() - 6.0),
            egui::Align2::LEFT_BOTTOM,
            pages,
            egui::FontId::proportional(12.0),
            if broken {
                egui::Color32::LIGHT_RED
            } else {
                visuals.text_color()
            },
        );
        // 右下にファイルの大きさ（フォルダの冊は中の画像の合計）
        painter.text(
            egui::pos2(rect.right() - 8.0, rect.bottom() - 6.0),
            egui::Align2::RIGHT_BOTTOM,
            format_size(row.size),
            egui::FontId::proportional(12.0),
            visuals.text_color(),
        );
    }

    /// 表紙テクスチャ（無ければ DB から読む。1 フレームの読み数は `budget` まで）。
    fn cover_texture(
        &mut self,
        ctx: &egui::Context,
        id: i64,
        budget: &mut usize,
    ) -> Option<egui::TextureHandle> {
        match self.covers.get(&id) {
            Some(CoverTex::Ready(tex)) => return Some(tex.clone()),
            Some(CoverTex::Failed) => return None,
            Some(CoverTex::Missing { at }) if at.elapsed() < RECHECK => return None,
            _ => {}
        }
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let entry = match self.index.as_ref().map(|ix| ix.cover(id)) {
            Some(Ok(Some(c))) => match image::load_from_memory(&c.jpeg) {
                Ok(img) => {
                    let size = [img.width() as usize, img.height() as usize];
                    let rgba = crate::decode::into_rgba(img);
                    let color = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                    let tex =
                        ctx.load_texture(format!("cover{id}"), color, egui::TextureOptions::LINEAR);
                    self.remember(id);
                    CoverTex::Ready(tex)
                }
                Err(_) => CoverTex::Failed,
            },
            // 裏で作っている最中なら後で問い直す。作り終わっていれば作れなかった冊
            Some(Ok(None)) if self.thumbs_running.load(Ordering::SeqCst) => {
                CoverTex::Missing { at: Instant::now() }
            }
            _ => CoverTex::Failed,
        };
        let tex = match &entry {
            CoverTex::Ready(tex) => Some(tex.clone()),
            _ => None,
        };
        self.covers.insert(id, entry);
        tex
    }

    /// テクスチャを持った順を覚え、上限を超えたら古い物を捨てる（次に見えたとき読み直す）。
    fn remember(&mut self, id: i64) {
        self.lru.push_back(id);
        while self.lru.len() > MAX_TEXTURES {
            if let Some(old) = self.lru.pop_front() {
                self.covers.remove(&old);
            }
        }
    }
}

/// フォルダの見出し。名前が空なら区切り線だけ（見出しなしのかたまりの前）。
fn draw_header(ui: &egui::Ui, rect: egui::Rect, label: &str) {
    let visuals = ui.visuals();
    let line = egui::Stroke::new(1.0, visuals.weak_text_color());
    let painter = ui.painter();
    if label.is_empty() {
        painter.hline(rect.x_range().shrink(8.0), rect.center().y, line);
        return;
    }
    painter.text(
        egui::pos2(rect.left() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(15.0),
        visuals.strong_text_color(),
    );
    painter.hline(rect.x_range().shrink(8.0), rect.bottom() - 3.0, line);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fit_width() {
        assert_eq!(grid_columns(0.0), 1);
        assert_eq!(grid_columns(199.0), 1);
        assert_eq!(grid_columns(200.0), 1);
        assert_eq!(grid_columns(900.0), 4);
    }

    #[test]
    fn selection_moves_and_clamps() {
        // 4 列・10 冊（1 かたまり）
        let rows = [0..4, 4..8, 8..10];
        assert_eq!(move_selection(0, 1, 0, &rows), 1);
        assert_eq!(move_selection(0, -1, 0, &rows), 0);
        assert_eq!(move_selection(9, 1, 0, &rows), 9);
        assert_eq!(move_selection(1, 0, 1, &rows), 5);
        assert_eq!(move_selection(7, 0, 1, &rows), 9); // 短い行では右端
        assert_eq!(move_selection(5, 0, -1, &rows), 1);
        assert_eq!(move_selection(1, 0, -1, &rows), 1); // 最上行では動かない
        assert_eq!(move_selection(9, 0, 3, &rows), 9);
        assert_eq!(move_selection(0, 1, 0, &[]), 0);
    }

    #[test]
    fn selection_keeps_column_across_segments() {
        // 4 列。0..2 / 2..7（2 行）/ 7..8 の 3 かたまり
        let rows = [0..2, 2..6, 6..7, 7..8];
        assert_eq!(move_selection(1, 0, 1, &rows), 3);
        assert_eq!(move_selection(5, 0, 1, &rows), 6);
        assert_eq!(move_selection(5, 0, -1, &rows), 1);
        assert_eq!(move_selection(1, 1, 0, &rows), 2); // 左右はかたまりをまたぐ
        assert_eq!(move_selection(0, 0, 3, &rows), 7);
    }

    fn seg(label: &str, range: Range<usize>) -> Segment {
        Segment {
            label: label.to_string(),
            range,
        }
    }

    #[test]
    fn every_folder_gets_a_heading_even_with_one_book() {
        let root = std::path::absolute("lib-root").unwrap();
        let paths: Vec<PathBuf> = [
            "top1.zip",
            "top2.zip",
            "a/1.zip",
            "a/2.zip",
            "b/only.zip",
            "c/only.zip",
            "d/x/1.zip",
            "d/x/2.zip",
        ]
        .iter()
        // 区切りは OS のものにする（索引のパスと同じ形）
        .map(|p| p.split('/').fold(root.clone(), |dir, part| dir.join(part)))
        .collect();
        let paths: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let x = Path::new("d").join("x").display().to_string();
        assert_eq!(
            segments(&paths, Some(&root)),
            [
                seg("", 0..2), // root 直下は見出しなし
                seg("a", 2..4),
                seg("b", 4..5), // 1 冊だけのフォルダにも見出しを付ける
                seg("c", 5..6),
                seg(&x, 6..8),
            ]
        );
        // root が無ければ見出しは全体のパス
        let all = segments(&paths, None);
        assert_eq!(all[0], seg(&root.display().to_string(), 0..2));
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn sizes_are_shown_in_about_three_digits() {
        assert_eq!(format_size(0), "0 KB");
        assert_eq!(format_size(1), "1 KB");
        assert_eq!(format_size(980 * 1024), "980 KB");
        assert_eq!(format_size(1024 * 1024), "1.00 MB");
        assert_eq!(format_size(12 * 1024 * 1024 + 300 * 1024), "12.3 MB");
        assert_eq!(format_size(123 * 1024 * 1024), "123 MB");
        assert_eq!(format_size(1_320_000_000), "1.23 GB");
    }

    #[test]
    fn layout_puts_each_segment_on_its_own_rows() {
        let segs = [seg("", 0..3), seg("a", 3..8), seg("", 8..9)];
        let lay = Layout::new(&segs, 4);
        assert_eq!(lay.rows, [0..3, 3..7, 7..8, 8..9]);
        // 先頭の見出しなしには区切りを置かない
        assert_eq!(lay.headers, [(CELL_H, 1), (3.0 * CELL_H + HEADER_H, 2)]);
        assert_eq!(lay.height, 4.0 * CELL_H + 2.0 * HEADER_H);
        // かたまりの先頭の行は見出しごと見せる
        assert_eq!(lay.span_of(3), (CELL_H, 2.0 * CELL_H + HEADER_H));
        assert_eq!(
            lay.span_of(7),
            (2.0 * CELL_H + HEADER_H, 3.0 * CELL_H + HEADER_H)
        );
    }
}
