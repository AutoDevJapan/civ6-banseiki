use syn::{Attribute, Expr, Lit, Meta};

const REASON: &str = "requires locally installed game data";
const TESTS: &str = include_str!("installed-game-tests.txt");

// Match only direct test functions explicitly listed for the official data suite.
pub(super) fn approved_ignore(name: &str, attrs: &[Attribute]) -> bool {
    let mut ignores = attrs.iter().filter(|attr| attr.path().is_ident("ignore"));
    let Some(ignore) = ignores.next() else {
        return false;
    };
    if ignores.next().is_some() || !TESTS.lines().any(|test| test == name) {
        return false;
    }
    matches!(&ignore.meta, Meta::NameValue(value)
        if matches!(&value.value, Expr::Lit(value)
            if matches!(&value.lit, Lit::Str(reason) if reason.value() == REASON)))
}
