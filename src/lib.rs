pub mod autopilot;
pub mod book;
pub mod cli;
pub mod cover;
pub mod decode;
pub mod drag;
pub mod fileops;
pub mod imgcheck;
pub mod index;
pub mod library;
pub mod natural;
pub mod neighbor;
pub mod scan;
pub mod view;

/// 索引ルートの既定値（設計 A-2）。実データ path をコードに書く唯一の場所。
pub const DEFAULT_ROOT: &str = r"D:\books";
