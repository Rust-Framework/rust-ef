//! The single identifier-quoting rule shared by the query compiler, the write
//! path (change executor / save pipeline / cascade) and the migration DDL
//! generator.
//!
//! Before 2.11 each of those layers carried its own copy of the quoting
//! algorithm (or none at all): `ISqlGenerator::quote_identifier` for queries,
//! `MigrationDialect::quote` for DDL, and raw `format!` interpolation for the
//! hand-built statements in the save pipeline. The copies drifted — DDL quoted
//! its table names while runtime `FROM` did not — so a table named `user`
//! could be created and then never read.
//!
//! The rule is now one value type: a dialect difference is *only* the pair of
//! delimiters, everything else (splitting a qualified name, doubling an
//! embedded delimiter) is shared. Identifiers are always quoted: deciding
//! "quote only when necessary" would require a per-dialect, per-version
//! reserved-word table, and every wrong guess is a runtime syntax error.

/// The delimiters a dialect wraps around an identifier.
///
/// `PostgreSQL` and `SQLite` use `"`, MySQL uses a backtick. Both are escaped
/// by doubling, which is why a single `close` character is enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuoteStyle {
    open: char,
    close: char,
}

impl QuoteStyle {
    /// `"identifier"` — `PostgreSQL` and `SQLite`.
    pub const ANSI: Self = Self::new('"', '"');
    /// `` `identifier` `` — MySQL (independent of `sql_mode=ANSI_QUOTES`).
    pub const MYSQL: Self = Self::new('`', '`');

    /// Creates a style from its delimiters.
    pub const fn new(open: char, close: char) -> Self {
        Self { open, close }
    }

    /// Quotes a possibly qualified identifier, one part at a time.
    ///
    /// `app.user` becomes `"app"."user"` / `` `app`.`user` ``. An embedded
    /// closing delimiter is doubled (`we"ird` → `"we""ird"`).
    pub fn quote(&self, identifier: &str) -> String {
        let mut out = String::with_capacity(identifier.len() + 4);
        for (index, part) in identifier.split('.').enumerate() {
            if index > 0 {
                out.push('.');
            }
            self.push_quoted(&mut out, part);
        }
        out
    }

    fn push_quoted(&self, out: &mut String, part: &str) {
        // A caller that already delimited its identifier would be quoted a
        // second time (`"""user"""`), which is valid-but-useless SQL naming a
        // different relation. The pre-2.11 workaround of hand-quoting must be
        // removed, not silently preserved: fail loudly in development.
        debug_assert!(
            !part.is_empty(),
            "empty identifier segment in a quoted name; \
             identifier positions must never receive request data or empty strings"
        );
        debug_assert!(
            !part.starts_with(self.open) && !part.ends_with(self.close),
            "identifier `{part}` is already delimited with `{}`; 2.11 quotes every \
             identifier itself, so pre-quoted names must be un-quoted at the call site",
            self.open
        );
        out.push(self.open);
        for ch in part.chars() {
            if ch == self.close {
                out.push(self.close);
            }
            out.push(ch);
        }
        out.push(self.close);
    }
}

#[cfg(test)]
mod tests {
    use super::QuoteStyle;

    #[test]
    fn plain_identifier_is_wrapped() {
        assert_eq!(QuoteStyle::ANSI.quote("users"), "\"users\"");
        assert_eq!(QuoteStyle::MYSQL.quote("users"), "`users`");
    }

    #[test]
    fn qualified_identifier_quotes_each_part() {
        assert_eq!(QuoteStyle::ANSI.quote("app.users"), "\"app\".\"users\"");
        assert_eq!(QuoteStyle::MYSQL.quote("app.users"), "`app`.`users`");
    }

    #[test]
    fn embedded_delimiter_is_doubled() {
        assert_eq!(QuoteStyle::ANSI.quote("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(QuoteStyle::MYSQL.quote("we`ird"), "`we``ird`");
    }

    #[test]
    fn reserved_words_are_quoted_like_any_other_identifier() {
        for name in ["user", "grant", "order", "select", "table", "default"] {
            assert_eq!(QuoteStyle::ANSI.quote(name), format!("\"{name}\""));
        }
    }

    #[test]
    fn mixed_case_is_preserved() {
        assert_eq!(QuoteStyle::ANSI.quote("OrderItems"), "\"OrderItems\"");
    }
}
