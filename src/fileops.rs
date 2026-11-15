//! 一覧からのファイル操作（削除・移動・フォルダ名の変更）の、ディスク側の処理。
//!
//! 冊（zip かフォルダ）をごみ箱へ送る・別のフォルダへ移す・空になったフォルダを消す。
//! 索引 DB の更新は呼び手（[`crate::library`]）がする。

use std::fs;
use std::path::{Component, Path, PathBuf};

/// ごみ箱へ送る（戻せる）。
pub fn trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}

/// 大文字小文字を区別せずに同じパスか（Windows の流儀。区切りの違いも吸収する）。
#[must_use]
pub fn same_path(a: &Path, b: &Path) -> bool {
    let mut a = a.components();
    let mut b = b.components();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if same_component(x, y) => {}
            _ => return false,
        }
    }
}

fn same_component(a: Component<'_>, b: Component<'_>) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}

/// `path` が `base` の下（`base` そのものは含まない）にあれば、`base` からの相対パス。
#[must_use]
pub fn strip_base<'a>(path: &'a Path, base: &Path) -> Option<&'a Path> {
    let mut rest = path.components();
    for b in base.components() {
        match rest.next() {
            Some(c) if same_component(c, b) => {}
            _ => return None,
        }
    }
    let rest = rest.as_path();
    (!rest.as_os_str().is_empty()).then_some(rest)
}

/// パスの並びに共通する先頭のフォルダ（無ければ `None`）。
#[must_use]
pub fn common_dir<'a>(dirs: impl IntoIterator<Item = &'a Path>) -> Option<PathBuf> {
    let mut dirs = dirs.into_iter();
    let mut common: Vec<Component<'a>> = dirs.next()?.components().collect();
    for dir in dirs {
        let same = common
            .iter()
            .zip(dir.components())
            .take_while(|(a, b)| same_component(**a, *b))
            .count();
        common.truncate(same);
    }
    (!common.is_empty()).then(|| common.iter().collect())
}

/// `src`（冊の zip かフォルダ）を `dest_dir` の下へ移し、移した先のパスを返す。
///
/// 移動先に同じ名前があれば上書きせずに失敗する。`dest_dir` が無ければ作る。
pub fn move_into(src: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or("ファイル名がありません")?;
    if same_path(dest_dir, src) || strip_base(dest_dir, src).is_some() {
        return Err("自分の中へは移せません".to_string());
    }
    let target = dest_dir.join(name);
    // `fs::rename` は Windows では黙って上書きするので、先に確かめる
    if target.exists() {
        return Err("移動先に同じ名前のファイルがあります".to_string());
    }
    fs::create_dir_all(dest_dir).map_err(|e| format!("移動先のフォルダを作れません: {e}"))?;
    fs::rename(src, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

/// 空になった `dir` を消す。親も空になれば `stop` の手前までさかのぼって消す（`stop` 自身と、
/// `stop` の外のフォルダは消さない）。消したフォルダを返す。
///
/// `fs::remove_dir` は空でないフォルダでは失敗するので、中身ごと消すことはない
/// （隠しファイルが残っているフォルダも残る）。
pub fn prune_empty_dirs(dir: &Path, stop: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let mut cur = dir;
    while strip_base(cur, stop).is_some() && fs::remove_dir(cur).is_ok() {
        removed.push(cur.to_path_buf());
        match cur.parent() {
            Some(parent) => cur = parent,
            None => break,
        }
    }
    removed
}

/// フォルダ `dir` の名前を `name` に変え（置き場所はそのまま）、新しいパスを返す。
///
/// 同じ名前のフォルダやファイルがあれば失敗する（大文字小文字だけの変更はできる）。
pub fn rename_dir(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if !valid_new_dir(name) || Path::new(name).components().count() != 1 {
        return Err("その名前は使えません".to_string());
    }
    let parent = dir.parent().ok_or("親のフォルダがありません")?;
    let target = parent.join(name);
    // `fs::rename` は Windows では空のフォルダを黙って置き換えるので、先に確かめる
    if target.exists() && !same_path(&target, dir) {
        return Err("同じ名前のフォルダがあります".to_string());
    }
    fs::rename(dir, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

/// 新しいフォルダの名前として使えるか（`base` の下に作る相対パス。`a\b` のように重ねてもよい）。
#[must_use]
pub fn valid_new_dir(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && !name.contains(['<', '>', ':', '"', '|', '?', '*'])
        && !name.chars().any(char::is_control)
        && Path::new(name).components().all(|c| match c {
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                // 末尾の空白・ピリオドは Windows が黙って落とすので、打った名前と違う物ができる
                !part.ends_with([' ', '.'])
            }
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_compare_without_case() {
        assert!(same_path(
            Path::new(r"C:\Books\A"),
            Path::new(r"c:\books\a")
        ));
        assert!(!same_path(Path::new(r"C:\Books\A"), Path::new(r"C:\Books")));
        assert_eq!(
            strip_base(Path::new(r"C:\Books\A\b.zip"), Path::new(r"c:\books")),
            Some(Path::new(r"A\b.zip"))
        );
        assert_eq!(
            strip_base(Path::new(r"C:\Books"), Path::new(r"C:\Books")),
            None
        );
        assert_eq!(
            strip_base(Path::new(r"C:\BooksX\a"), Path::new(r"C:\Books")),
            None
        );
    }

    #[test]
    fn common_dir_is_the_shared_prefix() {
        let dirs = [r"C:\Books\A\x", r"C:\books\A", r"C:\Books\B"];
        assert_eq!(
            common_dir(dirs.iter().map(Path::new)),
            Some(PathBuf::from(r"C:\Books"))
        );
        assert_eq!(
            common_dir([Path::new(r"C:\Books\A")]),
            Some(PathBuf::from(r"C:\Books\A"))
        );
        assert_eq!(common_dir(std::iter::empty::<&Path>()), None);
    }

    #[test]
    fn new_dir_names_are_checked() {
        for ok in ["シリーズA", r"a\b", "a/b", "v1.5 完全版"] {
            assert!(valid_new_dir(ok), "{ok}");
        }
        for bad in ["", "  ", r"..\x", r"C:\x", r"\x", "a?b", "a.", r"a \b", "."] {
            assert!(!valid_new_dir(bad), "{bad}");
        }
    }
}
