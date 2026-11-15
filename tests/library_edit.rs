//! 一覧からの削除（ごみ箱へ送る）・移動・複数選択を、ヘッドレス egui でフレームを回して確かめる。
//! ごみ箱は試験用の処理（その場で消す）に差し替える。

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{TmpDir, write_zip};
use eframe::egui;
use manga_viewer::index::Index;
use manga_viewer::library::Library;
use manga_viewer::view::{ViewApp, open_path};

const W: f32 = 900.0;
// 3 つのかたまり（見出し + 1 行ずつ）が全部見える高さ
const H: f32 = 1300.0;

fn fake_trash(path: &Path) -> Result<(), String> {
    let result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|e| e.to_string())
}

struct Harness {
    ctx: egui::Context,
    app: ViewApp,
    db: PathBuf,
    root: PathBuf,
    time: f64,
}

impl Harness {
    /// root に `books`（root からの相対パス）を置いて索引し、一覧を開く。
    fn new(t: &TmpDir, books: &[&str]) -> Harness {
        let root = t.0.join("root");
        for book in books {
            write_zip(&root.join(book), &["001.png"]);
        }
        let db = t.0.join("db/index.db");
        Index::open(&db).unwrap().reindex(&root).unwrap();
        let mut library = Library::open(&db, Some(&root)).unwrap();
        library.set_trash(fake_trash);
        let mut h = Harness {
            ctx: egui::Context::default(),
            app: ViewApp::with_library(library),
            db,
            root,
            time: 0.0,
        };
        h.frame(vec![]);
        h
    }

    /// 1 フレーム回して、描かれた文字列と位置を返す。
    fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
        self.time += 0.05;
        // 修飾キーの状態は入力に残るので、毎フレームこのフレームの分を先に伝える
        let modifiers = events
            .iter()
            .find_map(|e| match e {
                egui::Event::Key { modifiers, .. }
                | egui::Event::PointerButton { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        let mut all = vec![egui::Event::ModifiersChanged(modifiers)];
        all.extend(events);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(W, H),
            )),
            time: Some(self.time),
            events: all,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut out = self.ctx.run_ui(raw, |ui| app.show(ui));
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for clipped in &out.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        texts
    }

    fn text(&mut self) -> String {
        let texts = self.frame(vec![]);
        texts.into_iter().map(|(t, _)| t + "\n").collect()
    }

    fn key_with(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        self.frame(vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
    }

    fn key(&mut self, key: egui::Key) {
        self.key_with(key, egui::Modifiers::NONE);
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![egui::Event::Text(text.to_string())]);
    }

    /// 描かれている `text` の位置（マスの題名・見出し）。
    fn pos_of(&mut self, text: &str) -> egui::Pos2 {
        let texts = self.frame(vec![]);
        texts
            .iter()
            .find(|(t, _)| t == text)
            .unwrap_or_else(|| panic!("{text} が描かれていない: {texts:?}"))
            .1
            + egui::vec2(6.0, 6.0)
    }

    fn button(pos: egui::Pos2, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        }
    }

    fn click_with(&mut self, at: egui::Pos2, modifiers: egui::Modifiers) {
        self.frame(vec![egui::Event::PointerMoved(at)]);
        self.frame(vec![Self::button(at, true, modifiers)]);
        self.frame(vec![Self::button(at, false, modifiers)]);
    }

    /// `from` で押して `to` まで運んで離す。
    fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
        self.frame(vec![egui::Event::PointerMoved(from)]);
        self.frame(vec![]);
        self.frame(vec![Self::button(from, true, egui::Modifiers::NONE)]);
        for k in 1..=8 {
            let at = from + (to - from) * (k as f32 / 8.0);
            self.frame(vec![egui::Event::PointerMoved(at)]);
        }
        self.frame(vec![]);
        self.frame(vec![Self::button(to, false, egui::Modifiers::NONE)]);
        self.frame(vec![]);
    }

    fn library(&self) -> &Library {
        self.app.library().unwrap()
    }

    /// 一覧の冊（root からの相対パス、`/` 区切り）。
    fn shelf(&self) -> Vec<String> {
        self.library()
            .rows()
            .iter()
            .map(|r| {
                let rel = r.path.strip_prefix(&self.root).unwrap();
                rel.to_string_lossy().replace('\\', "/")
            })
            .collect()
    }

    /// 索引 DB に入っている冊の数（一覧と別に開いて数える）。
    fn indexed(&self) -> i64 {
        Index::open(&self.db).unwrap().count().unwrap()
    }
}

fn collect_text(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
    match shape {
        egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.pos)),
        egui::Shape::Vec(v) => v.iter().for_each(|s| collect_text(s, out)),
        _ => {}
    }
}

const BOOKS: [&str; 5] = [
    "alpha/a1.zip",
    "alpha/a2.zip",
    "beta/b1.zip",
    "beta/b2.zip",
    "solo/s1.zip",
];

#[test]
fn delete_asks_first_and_esc_keeps_the_file() {
    let t = TmpDir::new("edit-cancel");
    let mut h = Harness::new(&t, &BOOKS);
    h.key(egui::Key::Delete);
    let text = h.text();
    assert!(
        text.contains("このファイルをごみ箱へ送りますか？"),
        "{text}"
    );
    // 確認中の矢印は選択を動かさない
    h.key(egui::Key::ArrowRight);
    assert_eq!(h.library().selected(), 0);
    h.key(egui::Key::Escape);
    assert!(h.app.in_library(), "Esc は確認を閉じるだけ");
    assert!(h.root.join("alpha/a1.zip").exists());
    assert_eq!(h.shelf().len(), 5);
    assert!(!h.text().contains("ごみ箱へ送りますか"));
}

#[test]
fn delete_removes_the_file_the_row_and_the_emptied_folder() {
    let t = TmpDir::new("edit-delete");
    let mut h = Harness::new(&t, &BOOKS);
    h.key(egui::Key::End); // solo/s1
    h.key(egui::Key::Delete);
    h.key(egui::Key::Enter);
    assert!(!h.root.join("solo").exists(), "空になったフォルダが残った");
    assert_eq!(
        h.shelf(),
        ["alpha/a1.zip", "alpha/a2.zip", "beta/b1.zip", "beta/b2.zip"]
    );
    assert_eq!(h.indexed(), 4);
    assert_eq!(h.library().selected(), 3, "消した位置の近くを選ぶ");
    let text = h.text();
    assert!(text.contains("1 ファイルをごみ箱へ送りました"), "{text}");
    assert!(text.contains("空になったフォルダ 1 つ"), "{text}");

    // 冊が残っているフォルダは消さない
    h.key(egui::Key::Delete);
    h.key(egui::Key::Enter);
    assert!(!h.root.join("beta/b2.zip").exists());
    assert!(h.root.join("beta/b1.zip").exists());
}

#[test]
fn shift_selects_a_range_and_delete_takes_all_of_it() {
    let t = TmpDir::new("edit-range");
    let mut h = Harness::new(&t, &BOOKS);
    h.key_with(egui::Key::ArrowRight, egui::Modifiers::SHIFT);
    assert_eq!(h.library().targets(), [0, 1]);
    assert!(h.text().contains("2 ファイルを選択中"));
    h.key(egui::Key::Delete);
    assert!(h.text().contains("2 ファイルをごみ箱へ送りますか？"));
    h.key(egui::Key::Enter);
    assert!(!h.root.join("alpha").exists());
    assert!(h.root.exists(), "root は空になっても消さない");
    assert_eq!(h.shelf(), ["beta/b1.zip", "beta/b2.zip", "solo/s1.zip"]);
    assert_eq!(h.library().targets(), [0], "消した後は複数選択を解く");
}

#[test]
fn ctrl_click_adds_and_removes_and_esc_clears() {
    let t = TmpDir::new("edit-ctrl");
    let mut h = Harness::new(&t, &BOOKS);
    let b1 = h.pos_of("b1");
    let a2 = h.pos_of("a2");
    h.click_with(b1, egui::Modifiers::COMMAND);
    assert_eq!(h.library().targets(), [0, 2]);
    h.click_with(a2, egui::Modifiers::COMMAND);
    assert_eq!(h.library().targets(), [0, 1, 2]);
    h.click_with(b1, egui::Modifiers::COMMAND);
    assert_eq!(h.library().targets(), [0, 1]);
    // Shift + クリックは起点（最後に Ctrl で触った冊）からの範囲
    let s1 = h.pos_of("s1");
    h.click_with(s1, egui::Modifiers::SHIFT);
    assert_eq!(h.library().targets(), [2, 3, 4]);
    // 複数選択中の Esc は選択を解くだけ（窓は閉じない・冊も開かない）
    h.key(egui::Key::Escape);
    assert_eq!(h.library().targets(), [4]);
    assert!(h.app.in_library());
    // ただのクリックは 1 冊だけ選ぶ
    h.click_with(a2, egui::Modifiers::NONE);
    assert_eq!(h.library().targets(), [1]);
}

#[test]
fn move_picks_a_folder_from_the_list_and_keeps_the_book_in_the_index() {
    let t = TmpDir::new("edit-move");
    let mut h = Harness::new(&t, &BOOKS);
    let id = h.library().rows()[4].id;
    h.key(egui::Key::End); // solo/s1
    h.key(egui::Key::M);
    let text = h.text();
    assert!(text.contains("1 ファイルの移動先"), "{text}");
    for dir in ["alpha", "beta", "solo"] {
        assert!(
            text.contains(&format!("{dir}\n")),
            "{dir} が候補に無い: {text}"
        );
    }
    h.type_text("bet");
    let text = h.text();
    // 一覧の見出しの alpha は残る。候補からは消える
    assert_eq!(
        text.matches("alpha\n").count(),
        1,
        "絞り込まれていない: {text}"
    );
    h.key(egui::Key::Enter);
    assert!(h.root.join("beta/s1.zip").exists());
    assert!(
        !h.root.join("solo").exists(),
        "空になった元のフォルダが残った"
    );
    assert_eq!(
        h.shelf(),
        [
            "alpha/a1.zip",
            "alpha/a2.zip",
            "beta/b1.zip",
            "beta/b2.zip",
            "beta/s1.zip"
        ]
    );
    let lib = h.library();
    assert_eq!(lib.rows()[4].id, id, "索引の行（表紙）は引き継ぐ");
    assert_eq!(lib.selected(), 4, "移した冊を選ぶ");
    assert_eq!(h.indexed(), 5);
    assert!(h.text().contains("1 ファイルを「beta」へ移しました"));
    // 索引し直しても増減しない（置き場所が合っている）
    let report = Index::open(&h.db).unwrap().reindex(&h.root).unwrap();
    assert_eq!((report.added, report.removed), (0, 0), "{report:?}");
}

#[test]
fn move_can_make_a_new_folder_and_takes_the_whole_selection() {
    let t = TmpDir::new("edit-newdir");
    let mut h = Harness::new(&t, &BOOKS);
    h.key_with(egui::Key::ArrowRight, egui::Modifiers::SHIFT); // a1, a2
    h.key(egui::Key::M);
    h.type_text("新刊");
    let text = h.text();
    assert!(text.contains("新しいフォルダ「新刊」を作る"), "{text}");
    h.key(egui::Key::Enter);
    assert!(h.root.join("新刊/a1.zip").exists() && h.root.join("新刊/a2.zip").exists());
    assert!(!h.root.join("alpha").exists());
    assert!(h.text().contains("2 ファイルを「新刊」へ移しました"));
}

#[test]
fn move_does_not_overwrite_a_file_with_the_same_name() {
    let t = TmpDir::new("edit-clash");
    let mut h = Harness::new(
        &t,
        &["alpha/x.zip", "alpha/y.zip", "beta/x.zip", "beta/z.zip"],
    );
    h.key(egui::Key::M); // alpha/x
    h.type_text("beta");
    h.key(egui::Key::Enter);
    assert!(h.root.join("alpha/x.zip").exists(), "元のファイルが消えた");
    assert_eq!(h.shelf().len(), 4);
    let text = h.text();
    assert!(
        text.contains("移動先に同じ名前のファイルがあります"),
        "{text}"
    );
}

#[test]
fn dragging_a_cover_onto_a_folder_heading_moves_it() {
    let t = TmpDir::new("edit-drag");
    let mut h = Harness::new(&t, &BOOKS);
    // 表紙の上（題名の少し上）をつかんで、beta の見出しへ落とす
    let from = h.pos_of("a2") - egui::vec2(0.0, 80.0);
    let to = h.pos_of("beta");
    h.drag(from, to);
    assert!(h.root.join("beta/a2.zip").exists(), "{:?}", h.shelf());
    assert_eq!(
        h.shelf(),
        [
            "alpha/a1.zip",
            "beta/a2.zip",
            "beta/b1.zip",
            "beta/b2.zip",
            "solo/s1.zip"
        ]
    );
    // 見出しの無い所へ落としても何も起きない
    let from = h.pos_of("b1") - egui::vec2(0.0, 80.0);
    h.drag(from, egui::pos2(W - 40.0, H - 40.0));
    assert_eq!(h.shelf().len(), 5);
    assert!(h.root.join("beta/b1.zip").exists());
}

/// 上端にカーソルを当てて出る帯のごみ箱ボタンでも、Delete と同じ確認が出る。
#[test]
fn trash_button_on_the_top_bar_asks_like_delete() {
    let t = TmpDir::new("edit-trash-button");
    let mut h = Harness::new(&t, &BOOKS);
    h.key(egui::Key::Enter);
    assert_eq!(h.app.title(), "a1");
    // 帯を出していない間はボタンも無い
    h.frame(vec![egui::Event::PointerMoved(egui::pos2(
        W / 2.0,
        H / 2.0,
    ))]);
    assert_eq!(h.app.trash_button(), None);
    h.frame(vec![egui::Event::PointerMoved(egui::pos2(W / 2.0, 10.0))]);
    let button = h.app.trash_button().expect("帯にごみ箱ボタンが出る");
    assert!(
        button.right() >= W - 1.0 && button.top() <= 1.0,
        "右上の端: {button:?}"
    );

    h.click_with(button.center(), egui::Modifiers::NONE);
    assert!(h.app.confirming_delete());
    assert!(h.text().contains("このファイルをごみ箱へ送りますか？"));
    assert_eq!(h.app.trash_button(), None, "確認中は出さない");
    h.key(egui::Key::Escape);
    assert!(h.root.join("alpha/a1.zip").exists());

    h.click_with(button.center(), egui::Modifiers::NONE);
    h.key(egui::Key::Enter);
    assert!(!h.root.join("alpha/a1.zip").exists());
    assert_eq!(h.app.title(), "a2", "次のファイルを開く");
}

/// 冊を開いて読んでいる途中でも Delete で消せる。消した後は次のファイルを開く。
#[test]
fn delete_while_reading_asks_then_opens_the_next_file() {
    let t = TmpDir::new("edit-reading");
    let mut h = Harness::new(&t, &BOOKS);
    h.key(egui::Key::ArrowRight); // alpha/a2
    h.key(egui::Key::Enter);
    assert_eq!(h.app.title(), "a2");
    h.key(egui::Key::Delete);
    assert!(h.app.confirming_delete());
    assert!(h.text().contains("このファイルをごみ箱へ送りますか？"));
    // 確認中の Esc は確認を閉じるだけ（一覧へ戻らない・消さない）
    h.key(egui::Key::Escape);
    assert!(!h.app.confirming_delete() && !h.app.in_library());
    assert!(h.root.join("alpha/a2.zip").exists());

    h.key(egui::Key::Delete);
    h.key(egui::Key::Enter);
    assert!(!h.root.join("alpha/a2.zip").exists());
    assert_eq!(h.app.title(), "b1", "次のファイルを開く");
    assert_eq!(h.indexed(), 4);
    assert!(h.text().contains("ごみ箱へ送りました"));
    // 一覧へ戻ると、消した冊は無く、読んでいた冊が選ばれている
    h.key(egui::Key::Escape);
    assert!(h.app.in_library());
    assert_eq!(
        h.shelf(),
        ["alpha/a1.zip", "beta/b1.zip", "beta/b2.zip", "solo/s1.zip"]
    );
    assert_eq!(h.library().selected(), 1);
}

#[test]
fn delete_while_reading_the_last_file_opens_the_previous_then_returns_to_the_list() {
    let t = TmpDir::new("edit-reading-last");
    let mut h = Harness::new(&t, &["alpha/a1.zip", "solo/s1.zip"]);
    h.key(egui::Key::End);
    h.key(egui::Key::Enter);
    assert_eq!(h.app.title(), "s1");
    h.key(egui::Key::Delete);
    h.key(egui::Key::Enter);
    assert!(!h.root.join("solo").exists(), "空になったフォルダが残った");
    assert_eq!(h.app.title(), "a1", "次が無ければ前のファイルを開く");
    // 最後の 1 冊を消すと一覧へ戻る（root は残す）
    h.key(egui::Key::Delete);
    h.key(egui::Key::Enter);
    assert!(h.app.in_library());
    assert!(h.shelf().is_empty());
    assert!(h.root.exists() && !h.root.join("alpha").exists());
    assert_eq!(h.indexed(), 0);
}

/// 索引なしで直接開いた冊も消せる（隣は同じフォルダの自然順）。
#[test]
fn delete_while_reading_works_without_an_index() {
    let t = TmpDir::new("edit-reading-direct");
    let dir = t.0.join("only");
    write_zip(&dir.join("v1.zip"), &["001.png"]);
    write_zip(&dir.join("v2.zip"), &["001.png"]);
    let (title, book) = open_path(&dir.join("v1.zip")).unwrap();
    let mut app = ViewApp::new(title, book, 0, None);
    app.set_trash(fake_trash);
    let mut h = Harness {
        ctx: egui::Context::default(),
        app,
        db: PathBuf::new(),
        root: dir.clone(),
        time: 0.0,
    };
    h.frame(vec![]);
    h.key(egui::Key::Delete);
    h.key(egui::Key::Enter);
    assert!(!dir.join("v1.zip").exists());
    assert_eq!(h.app.title(), "v2");
    h.key(egui::Key::Delete);
    h.key(egui::Key::Enter);
    assert!(!dir.exists(), "空になったフォルダが残った");
    assert!(t.0.exists(), "その上のフォルダまで消した");
    assert!(!h.app.in_library());
    assert_eq!(h.app.window_title(), "manga-viewer");
}

/// F2 で、今いるファイルのフォルダの名前を変える。索引の行は引き継ぐ（作り直さない）。
#[test]
fn f2_renames_the_folder_and_keeps_the_index_rows() {
    let t = TmpDir::new("edit-rename");
    let mut h = Harness::new(&t, &BOOKS);
    h.key(egui::Key::ArrowRight); // alpha/a2
    let ids: Vec<i64> = h.library().rows().iter().map(|r| r.id).collect();
    h.key(egui::Key::F2);
    let text = h.text();
    assert!(text.contains("フォルダ名の変更"), "{text}");
    // 今の名前が入っていて全部選ばれているので、打てば置き換わる
    h.type_text("zeta");
    h.key(egui::Key::Enter);
    assert!(!h.root.join("alpha").exists());
    assert!(h.root.join("zeta/a1.zip").exists() && h.root.join("zeta/a2.zip").exists());
    assert_eq!(
        h.shelf(),
        [
            "beta/b1.zip",
            "beta/b2.zip",
            "solo/s1.zip",
            "zeta/a1.zip",
            "zeta/a2.zip"
        ]
    );
    let now: Vec<i64> = h.library().rows().iter().map(|r| r.id).collect();
    assert_eq!(now, [ids[2], ids[3], ids[4], ids[0], ids[1]]);
    assert_eq!(h.library().selected(), 4, "選んでいたファイルを選んだまま");
    assert!(h.text().contains("フォルダ名を「zeta」に変えました"));
    // 索引し直しても増減が無い（置き場所が合っている）
    let report = Index::open(&h.db).unwrap().reindex(&h.root).unwrap();
    assert_eq!((report.added, report.removed), (0, 0));
}

/// 同じ名前のフォルダがあるとき・使えない名前のときは、変えずに理由を出して画面を残す。
#[test]
fn rename_refuses_a_taken_or_invalid_name_and_esc_cancels() {
    let t = TmpDir::new("edit-rename-clash");
    let mut h = Harness::new(&t, &BOOKS);
    h.key(egui::Key::F2);
    h.type_text("beta");
    h.key(egui::Key::Enter);
    let text = h.text();
    assert!(text.contains("同じ名前のフォルダがあります"), "{text}");
    assert!(h.root.join("alpha/a1.zip").exists());
    // 画面は残っているので、そのまま打ち直せる
    h.type_text("a/b");
    h.key(egui::Key::Enter);
    assert!(h.text().contains("その名前は使えません"));
    h.key(egui::Key::Escape);
    assert!(h.app.in_library(), "Esc は画面を閉じるだけ");
    assert!(!h.text().contains("フォルダ名の変更"));
    assert_eq!(h.shelf(), BOOKS);
}
