//! 一覧からの削除（ごみ箱へ送る）・移動・フォルダ名の変更。確認・移動先の選択・名前の入力の画面と、
//! ディスク・索引への反映。
//!
//! 対象は [`Library::targets`]（複数選択があればそれ、無ければ選んでいる 1 冊）。
//! 冊が無くなって空になったフォルダは消す（`base` の手前まで。[`fileops::prune_empty_dirs`]）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui;

use super::{Layout, Library, segments};
use crate::fileops;
use crate::natural::natural_cmp;

/// 確認に名前を並べる上限（それ以上は「ほか n ファイル」）。
const LISTED: usize = 6;
/// 画面の幅の上限と、内側の余白。
const PANEL_W: f32 = 520.0;
const MARGIN: f32 = 20.0;
const BUTTON: egui::Vec2 = egui::vec2(160.0, 40.0);

/// 一覧の上に出す画面。
pub(super) enum Dialog {
    /// ごみ箱へ送る前の確認
    Delete,
    /// 移動先のフォルダを選ぶ
    Move(Picker),
    /// フォルダの名前を変える
    Rename(Renamer),
}

impl Dialog {
    pub(super) fn pick() -> Dialog {
        Dialog::Move(Picker::default())
    }
}

/// 移動先の選択の状態。
#[derive(Default)]
pub(super) struct Picker {
    /// 絞り込み（新しいフォルダの名前にもなる）
    query: String,
    /// 候補の中で選んでいる位置
    cursor: usize,
    /// 候補のフォルダ（出した最初のフレームで作る）
    all: Option<Vec<Dest>>,
    focused: bool,
}

/// フォルダ名の変更の状態。
pub(super) struct Renamer {
    /// 名前を変えるフォルダ
    dir: PathBuf,
    /// 打っている新しい名前
    name: String,
    focused: bool,
    /// 変えられなかった理由（画面に出したままやり直せる）
    error: Option<String>,
}

#[derive(Clone)]
struct Dest {
    dir: PathBuf,
    label: String,
}

enum Choice {
    Open,
    Cancel,
    Dir(PathBuf),
}

impl Library {
    /// 出している画面を描き、答えが出たら実行する。`keys` が偽（出したフレーム）はキーで答えない。
    pub(super) fn show_dialog(&mut self, ui: &mut egui::Ui, keys: bool) {
        match self.dialog.take() {
            None => {}
            Some(Dialog::Delete) => match self.confirm_delete(ui, keys) {
                Some(true) => self.delete_targets(),
                Some(false) => {}
                None => self.dialog = Some(Dialog::Delete),
            },
            Some(Dialog::Move(mut picker)) => match self.pick_folder(ui, &mut picker, keys) {
                Choice::Open => self.dialog = Some(Dialog::Move(picker)),
                Choice::Cancel => {}
                Choice::Dir(dir) => self.move_targets(&dir),
            },
            Some(Dialog::Rename(mut renamer)) => match rename_form(ui, &mut renamer, keys) {
                None => self.dialog = Some(Dialog::Rename(renamer)),
                Some(false) => {}
                Some(true) => {
                    // 変えられなかったら、理由を出して画面を残す
                    if let Err(e) = self.rename_folder(&renamer.dir, &renamer.name) {
                        renamer.error = Some(e);
                        // Enter で入力欄から外れるので、すぐ打ち直せるよう戻す
                        renamer.focused = false;
                        self.dialog = Some(Dialog::Rename(renamer));
                    }
                }
            },
        }
    }

    /// ごみ箱へ送る前の確認。Enter = 送る / Esc = やめる。
    fn confirm_delete(&self, ui: &mut egui::Ui, keys: bool) -> Option<bool> {
        let targets = self.targets();
        if targets.is_empty() {
            return Some(false);
        }
        let titles: Vec<&str> = targets
            .iter()
            .map(|&i| self.rows[i].title.as_str())
            .collect();
        confirm_trash(ui, &titles, keys)
    }

    /// 閲覧中に消した冊（`path`。もうディスクには無い）を、索引と一覧から外す。
    /// 空になったフォルダも消す。
    pub(crate) fn forget_deleted(&mut self, path: &Path) {
        if let Some(row) = self.rows.iter().find(|r| fileops::same_path(&r.path, path)) {
            let id = row.id;
            if let Some(index) = &self.index
                && let Err(e) = index.remove_book(id)
            {
                self.status = Some(format!("索引から消せません: {e}"));
            }
            self.covers.remove(&id);
            self.lru.retain(|x| *x != id);
        }
        let dirs: Vec<PathBuf> = path.parent().map(Path::to_path_buf).into_iter().collect();
        self.prune(&dirs);
        self.reload();
    }

    /// ごみ箱へ送る処理（閲覧中の削除も、試験で差し替えた同じ処理を使う）。
    pub(crate) fn trash_fn(&self) -> fn(&Path) -> Result<(), String> {
        self.trash
    }

    /// 移動先を選ぶ。名前を打つと絞り込み、無い名前なら新しいフォルダとして作れる。
    /// ↑/↓ で選び、Enter で移す。Esc でやめる。
    fn pick_folder(&self, ui: &mut egui::Ui, picker: &mut Picker, keys: bool) -> Choice {
        let count = self.targets().len();
        if count == 0 {
            return Choice::Cancel;
        }
        let all = picker.all.get_or_insert_with(|| self.destinations());
        let query = picker.query.trim().to_lowercase();
        let mut shown: Vec<Dest> = all
            .iter()
            .filter(|d| query.is_empty() || d.label.to_lowercase().contains(&query))
            .cloned()
            .collect();
        if let Some(base) = &self.base
            && fileops::valid_new_dir(&picker.query)
        {
            let name = picker.query.trim();
            let dir = base.join(name);
            if !all.iter().any(|d| fileops::same_path(&d.dir, &dir)) {
                shown.push(Dest {
                    dir,
                    label: format!("新しいフォルダ「{name}」を作る"),
                });
            }
        }
        picker.cursor = picker.cursor.min(shown.len().saturating_sub(1));

        let mut choice = Choice::Open;
        let mut moved = false;
        if keys {
            let (up, down, enter, esc) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::Enter),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if up || down {
                let last = shown.len().saturating_sub(1);
                picker.cursor = if down {
                    (picker.cursor + 1).min(last)
                } else {
                    picker.cursor.saturating_sub(1)
                };
                moved = true;
            }
            if esc {
                choice = Choice::Cancel;
            } else if enter && let Some(dest) = shown.get(picker.cursor) {
                choice = Choice::Dir(dest.dir.clone());
            }
        }

        modal(ui, "library-move", |ui| {
            ui.vertical_centered(|ui| {
                let title = format!("{count} ファイルの移動先");
                ui.label(egui::RichText::new(title).size(20.0).strong());
            });
            ui.add_space(12.0);
            let edit = ui.add(
                egui::TextEdit::singleline(&mut picker.query)
                    .hint_text("フォルダ名で絞り込む / 新しいフォルダ名")
                    .desired_width(f32::INFINITY),
            );
            if !std::mem::replace(&mut picker.focused, true) {
                edit.request_focus();
            }
            if edit.changed() {
                picker.cursor = 0;
                ui.ctx().request_repaint();
            }
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("library-move-list")
                .max_height(320.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if shown.is_empty() {
                        ui.label("当てはまるフォルダがありません");
                    }
                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                        for (k, dest) in shown.iter().enumerate() {
                            let resp = ui.selectable_label(k == picker.cursor, &dest.label);
                            if moved && k == picker.cursor {
                                resp.scroll_to_me(None);
                            }
                            if resp.clicked() {
                                choice = Choice::Dir(dest.dir.clone());
                            }
                        }
                    });
                });
        });
        choice
    }

    /// 移動先の候補: `base` と、その下で冊が置いてあるフォルダ（途中のフォルダも）。
    fn destinations(&self) -> Vec<Dest> {
        let base = self.base.as_deref();
        let label = |dir: &Path| {
            base.and_then(|b| fileops::strip_base(dir, b))
                .unwrap_or(dir)
                .display()
                .to_string()
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for row in &self.rows {
            let mut dir = row.path.parent();
            while let Some(d) = dir {
                let inside = base.is_none_or(|b| fileops::strip_base(d, b).is_some());
                // 見たフォルダは、その親も見てある
                if !inside || !seen.insert(d.to_string_lossy().to_lowercase()) {
                    break;
                }
                out.push(Dest {
                    dir: d.to_path_buf(),
                    label: label(d),
                });
                // `base` が無ければどこまでさかのぼるか決められないので、置いてあるフォルダだけ
                dir = base.and(d.parent());
            }
        }
        out.sort_by(|a, b| natural_cmp(&a.label, &b.label));
        if let Some(base) = base {
            out.insert(
                0,
                Dest {
                    dir: base.to_path_buf(),
                    label: base.display().to_string(),
                },
            );
        }
        out
    }

    /// 対象をごみ箱へ送り、索引から消す。
    fn delete_targets(&mut self) {
        let targets = self.targets();
        let Some(&first) = targets.first() else {
            return;
        };
        let (mut done, mut errors, mut dirs) = (0, Vec::new(), Vec::new());
        for &i in &targets {
            let row = &self.rows[i];
            // もうディスクに無い冊は、索引から消すだけ
            let result = if row.path.exists() {
                (self.trash)(&row.path)
            } else {
                Ok(())
            };
            let result = result.and_then(|()| match &self.index {
                Some(index) => index.remove_book(row.id).map_err(|e| e.to_string()),
                None => Ok(()),
            });
            match result {
                Ok(()) => {
                    done += 1;
                    dirs.extend(row.path.parent().map(Path::to_path_buf));
                    let id = row.id;
                    self.covers.remove(&id);
                    self.lru.retain(|x| *x != id);
                }
                Err(e) => errors.push(format!("{}: {e}", row.title)),
            }
        }
        let pruned = self.prune(&dirs);
        self.reload();
        self.select_only(first.min(self.rows.len().saturating_sub(1)));
        self.scroll_to_selected = true;
        self.report(
            format!("{done} ファイルをごみ箱へ送りました"),
            done,
            pruned,
            "ごみ箱へ送れませんでした",
            &errors,
        );
    }

    /// 対象を `dest` のフォルダへ移し、索引の置き場所を書き換える（表紙はそのまま使う）。
    pub(super) fn move_targets(&mut self, dest: &Path) {
        let (mut moved, mut errors, mut dirs) = (Vec::new(), Vec::new(), Vec::new());
        for i in self.targets() {
            let row = &self.rows[i];
            let Some(from) = row.path.parent() else {
                continue;
            };
            if fileops::same_path(from, dest) {
                continue;
            }
            let result = fileops::move_into(&row.path, dest).and_then(|to| match &self.index {
                Some(index) => index
                    .move_book(row.id, &to)
                    .map(|()| to)
                    .map_err(|e| e.to_string()),
                None => Ok(to),
            });
            match result {
                Ok(to) => {
                    moved.push(to);
                    dirs.push(from.to_path_buf());
                }
                Err(e) => errors.push(format!("{}: {e}", row.title)),
            }
        }
        let pruned = self.prune(&dirs);
        self.reload();
        if let Some(first) = moved.first() {
            self.select_path(first);
        }
        let name = self
            .base
            .as_deref()
            .and_then(|b| fileops::strip_base(dest, b))
            .unwrap_or(dest)
            .display()
            .to_string();
        let text = if moved.is_empty() && errors.is_empty() {
            "すでにそのフォルダにあります".to_string()
        } else {
            format!("{} ファイルを「{name}」へ移しました", moved.len())
        };
        let shown = moved.len().max(usize::from(errors.is_empty()));
        self.report(text, shown, pruned, "移せませんでした", &errors);
    }

    /// `si` 番目のかたまりのフォルダの名前を変える画面を出す。`base` 自身と、その外のフォルダは変えない。
    pub(super) fn ask_rename(&mut self, si: usize) {
        let Some(dir) = self.segment_dir(si) else {
            return;
        };
        let inside = self
            .base
            .as_deref()
            .is_some_and(|b| fileops::strip_base(&dir, b).is_some());
        let Some(name) = dir.file_name().filter(|_| inside) else {
            self.info = Some("このフォルダの名前は一覧からは変えられません".to_string());
            return;
        };
        self.dialog = Some(Dialog::Rename(Renamer {
            name: name.to_string_lossy().into_owned(),
            dir,
            focused: false,
            error: None,
        }));
    }

    /// フォルダ `dir` の名前を `name` に変え、その下の冊の索引の置き場所を書き換える（表紙はそのまま使う）。
    fn rename_folder(&mut self, dir: &Path, name: &str) -> Result<(), String> {
        let name = name.trim();
        if dir
            .file_name()
            .is_some_and(|old| old.to_string_lossy() == name)
        {
            return Ok(());
        }
        let renamed = fileops::rename_dir(dir, name)?;
        let moved = |path: &Path| fileops::strip_base(path, dir).map(|rest| renamed.join(rest));
        let mut errors = Vec::new();
        if let Some(index) = &self.index {
            for row in &self.rows {
                if let Some(to) = moved(&row.path)
                    && let Err(e) = index.move_book(row.id, &to)
                {
                    errors.push(format!("{}: {e}", row.title));
                }
            }
        }
        // 選んでいた冊は、名前が変わっても選んだままにする
        let selected = self.rows.get(self.selected).map(|r| r.path.clone());
        self.reload();
        if let Some(path) = selected {
            self.select_path(&moved(&path).unwrap_or(path));
        }
        self.info = Some(format!("フォルダ名を「{name}」に変えました"));
        self.status = (!errors.is_empty()).then(|| {
            format!(
                "{} ファイルは索引を書き換えられませんでした  {}",
                errors.len(),
                errors.join(" / ")
            )
        });
        Ok(())
    }

    /// 冊が無くなったフォルダのうち、空になったものを消す。消した数を返す。
    fn prune(&self, dirs: &[PathBuf]) -> usize {
        let Some(base) = &self.base else {
            return 0;
        };
        dirs.iter()
            .map(|dir| fileops::prune_empty_dirs(dir, base).len())
            .sum()
    }

    /// 操作の結果を状態欄に出す（失敗は赤字）。
    fn report(
        &mut self,
        text: String,
        done: usize,
        pruned: usize,
        failed: &str,
        errors: &[String],
    ) {
        self.info = (done > 0).then(|| {
            if pruned > 0 {
                format!("{text}（空になったフォルダ {pruned} つを消しました）")
            } else {
                text
            }
        });
        self.status = (!errors.is_empty()).then(|| {
            format!(
                "{} ファイルは{failed}  {}",
                errors.len(),
                errors.join(" / ")
            )
        });
    }

    /// 索引から一覧を読み直す（選択は呼び手が決め直す）。
    fn reload(&mut self) {
        let Some(index) = &self.index else {
            return;
        };
        let rows = match &self.root {
            Some(root) => index.books_under(root),
            None => index.books(),
        };
        match rows {
            Ok(rows) => {
                self.rows = rows;
                let paths: Vec<&Path> = self.rows.iter().map(|r| r.path.as_path()).collect();
                self.segments = segments(&paths, self.root.as_deref());
                // 行の割り付けは次のフレームの頭で作り直す
                self.layout = Layout::default();
            }
            Err(e) => self.status = Some(format!("一覧を読み直せません: {e}")),
        }
        self.marked.clear();
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.anchor = self.selected;
    }
}

/// ごみ箱へ送る前の確認（一覧と閲覧中で同じ画面）。`titles` は送るファイルの名前。
/// Enter = 送る / Esc = やめる。`keys` が偽（出したフレーム）はキーで答えない。
pub(crate) fn confirm_trash(ui: &mut egui::Ui, titles: &[&str], keys: bool) -> Option<bool> {
    let mut answer = None;
    if keys {
        ui.input(|i| {
            if i.key_pressed(egui::Key::Enter) {
                answer = Some(true);
            } else if i.key_pressed(egui::Key::Escape) {
                answer = Some(false);
            }
        });
    }
    let title = if titles.len() == 1 {
        "このファイルをごみ箱へ送りますか？".to_string()
    } else {
        format!("{} ファイルをごみ箱へ送りますか？", titles.len())
    };
    modal(ui, "confirm-trash", |ui| {
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(title).size(20.0).strong());
        });
        ui.add_space(12.0);
        for name in titles.iter().take(LISTED) {
            ui.add(egui::Label::new(*name).truncate());
        }
        if titles.len() > LISTED {
            ui.label(format!("ほか {} ファイル", titles.len() - LISTED));
        }
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            let gap = 16.0;
            ui.spacing_mut().item_spacing.x = gap;
            ui.add_space(((ui.available_width() - BUTTON.x * 2.0 - gap) / 2.0).max(0.0));
            let send = egui::Button::new(egui::RichText::new("ごみ箱へ送る").strong())
                .fill(ui.visuals().selection.bg_fill)
                .min_size(BUTTON);
            if ui.add(send).clicked() {
                answer = Some(true);
            }
            if ui
                .add(egui::Button::new("やめる").min_size(BUTTON))
                .clicked()
            {
                answer = Some(false);
            }
        });
    });
    answer
}

/// フォルダ名を打つ画面。Enter = 変える / Esc = やめる。出したときは今の名前を全部選んでおく。
fn rename_form(ui: &mut egui::Ui, renamer: &mut Renamer, keys: bool) -> Option<bool> {
    let mut answer = None;
    if keys {
        ui.input(|i| {
            if i.key_pressed(egui::Key::Enter) {
                answer = Some(true);
            } else if i.key_pressed(egui::Key::Escape) {
                answer = Some(false);
            }
        });
    }
    modal(ui, "library-rename", |ui| {
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new("フォルダ名の変更").size(20.0).strong());
        });
        ui.add_space(12.0);
        let mut out = egui::TextEdit::singleline(&mut renamer.name)
            .desired_width(f32::INFINITY)
            .show(ui);
        if !std::mem::replace(&mut renamer.focused, true) {
            out.response.request_focus();
            let end = egui::text::CCursor::new(renamer.name.chars().count());
            let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), end);
            out.state.cursor.set_char_range(Some(all));
            out.state.store(ui.ctx(), out.response.id);
        }
        if out.response.changed() {
            renamer.error = None;
        }
        if let Some(error) = &renamer.error {
            ui.colored_label(egui::Color32::LIGHT_RED, error);
        }
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            let gap = 16.0;
            ui.spacing_mut().item_spacing.x = gap;
            ui.add_space(((ui.available_width() - BUTTON.x * 2.0 - gap) / 2.0).max(0.0));
            let apply = egui::Button::new(egui::RichText::new("変える").strong())
                .fill(ui.visuals().selection.bg_fill)
                .min_size(BUTTON);
            if ui.add(apply).clicked() {
                answer = Some(true);
            }
            if ui
                .add(egui::Button::new("やめる").min_size(BUTTON))
                .clicked()
            {
                answer = Some(false);
            }
        });
    });
    answer
}

/// 窓の中央に浮かせる画面（背景は暗くする）。閲覧中の確認（view.rs の `show_prompt`）と同じ作りで、
/// `Area` を使わないので出したフレームから見える。高さは前フレームの実寸で中央に寄せる。
fn modal(ui: &mut egui::Ui, key: &'static str, add: impl FnOnce(&mut egui::Ui)) {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect();
    let dim = egui::LayerId::new(egui::Order::Middle, egui::Id::unique((key, "dim")));
    ctx.layer_painter(dim)
        .rect_filled(screen, 0.0, egui::Color32::from_black_alpha(150));

    let width = (screen.width() - 32.0).clamp(200.0, PANEL_W);
    let height_id = egui::Id::unique((key, "height"));
    let height = ctx.data(|d| d.get_temp::<f32>(height_id)).unwrap_or(200.0);
    // 前フレームの高さは置く位置を決めるのにだけ使う（中身が伸びられるよう、下は窓の端まで空けておく）
    let top = egui::Rect::from_center_size(screen.center(), egui::vec2(width, height)).min;
    let rect = egui::Rect::from_min_max(
        egui::pos2(top.x, top.y.max(screen.top() + 16.0)),
        egui::pos2(top.x + width, screen.bottom() - 16.0),
    );
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique(key));
    let mut panel = ui.new_child(egui::UiBuilder::new().layer_id(layer).max_rect(rect));
    let shown = egui::Frame::popup(panel.style())
        .inner_margin(egui::Margin::same(MARGIN as i8))
        .corner_radius(14)
        .show(&mut panel, |ui| {
            ui.set_width(width - MARGIN * 2.0);
            add(ui);
        });
    let measured = shown.response.rect.height();
    if (measured - height).abs() > 0.5 {
        ctx.data_mut(|d| d.insert_temp(height_id, measured));
        ctx.request_repaint();
    }
}
