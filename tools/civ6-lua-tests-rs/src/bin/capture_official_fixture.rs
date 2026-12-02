//! Generate a local test fixture from an installed copy of Civ6 with Gathering Storm.
use civ6_lua_tests_rs::official;

fn main() {
    let game = std::env::args_os()
        .nth(1)
        .expect("provide the Civ6 asset directory");
    let db = official::installed_official_db(std::path::Path::new(&game));
    let path = official::snapshot_path();
    official::capture_snapshot(&db, &path);
    println!(
        "公式GSデータの全行とスキーマを照合し、戦国パックのSQLを検証しました。ローカルfixtureの保存先は {} です。",
        path.display()
    );
}
