//! Zero-dependency loader for golden TSV tables: `#` comments, a header row, `i64` cells.

use std::{collections::HashMap, fmt};

/// A malformed golden table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoldenError {
    /// No header row before the end of the text.
    MissingHeader,
    /// A row has `got` cells where the header has `want` (1-based line).
    ColumnCount { line: usize, want: usize, got: usize },
    /// A cell is not an `i64` (1-based line).
    BadInt { line: usize, column: String, cell: String },
    /// `Golden::col` was asked for a column the header lacks.
    MissingColumn(String),
}

impl fmt::Display for GoldenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHeader => f.write_str("golden table has no header row"),
            Self::ColumnCount { line, want, got } => write!(f, "line {line}: {got} cells, header has {want}"),
            Self::BadInt { line, column, cell } => write!(f, "line {line}: column {column}: {cell:?} is not an i64"),
            Self::MissingColumn(name) => write!(f, "golden table has no column {name:?}"),
        }
    }
}

impl std::error::Error for GoldenError {}

/// A parsed golden table. `oracle` holds the `# oracle <sha> <relpath>` comment, when present.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Golden {
    pub oracle: Option<(String, String)>,
    pub header: Vec<String>,
    pub rows: Vec<Vec<i64>>,
}

impl Golden {
    pub fn parse(text: &str) -> Result<Self, GoldenError> {
        let mut table = Self::default();
        let mut have_header = false;
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            if let Some(comment) = raw.strip_prefix('#') {
                let mut words = comment.split_whitespace();
                if words.next() == Some("oracle")
                    && let (Some(sha), Some(path)) = (words.next(), words.next())
                {
                    table.oracle = Some((sha.to_owned(), path.to_owned()));
                }
                continue;
            }
            if raw.trim().is_empty() {
                continue;
            }
            let cells: Vec<&str> = raw.split('\t').map(str::trim).collect();
            if !have_header {
                table.header = cells.iter().map(|c| (*c).to_owned()).collect();
                have_header = true;
                continue;
            }
            if cells.len() != table.header.len() {
                return Err(GoldenError::ColumnCount { line, want: table.header.len(), got: cells.len() });
            }
            let row = cells
                .iter()
                .zip(&table.header)
                .map(|(cell, column)| {
                    cell.parse().map_err(|_| GoldenError::BadInt { line, column: column.clone(), cell: (*cell).to_owned() })
                })
                .collect::<Result<_, _>>()?;
            table.rows.push(row);
        }
        if have_header { Ok(table) } else { Err(GoldenError::MissingHeader) }
    }

    /// The index of column `name`.
    pub fn col(&self, name: &str) -> Result<usize, GoldenError> {
        self.header.iter().position(|h| h == name).ok_or_else(|| GoldenError::MissingColumn(name.to_owned()))
    }

    /// Every row as a map from column name to value.
    pub fn records(&self) -> impl Iterator<Item = HashMap<&str, i64>> {
        self.rows.iter().map(|row| self.header.iter().map(String::as_str).zip(row.iter().copied()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# oracle abc123 tests/oracle/foo.h\n# note\nlevel\tvalue\n\n1\t-5\n2\t300\n";

    #[test]
    fn parses_comments_header_and_rows() {
        let g = Golden::parse(SAMPLE).unwrap();
        assert_eq!(g.oracle, Some(("abc123".into(), "tests/oracle/foo.h".into())));
        assert_eq!(g.header, ["level", "value"]);
        assert_eq!(g.rows, [vec![1, -5], vec![2, 300]]);
        assert_eq!(g.col("value"), Ok(1));
        let first = g.records().next().unwrap();
        assert_eq!((first["level"], first["value"]), (1, -5));
    }

    #[test]
    fn missing_header_and_column_are_errors() {
        assert_eq!(Golden::parse("# only comments\n"), Err(GoldenError::MissingHeader));
        let g = Golden::parse(SAMPLE).unwrap();
        assert_eq!(g.col("nope"), Err(GoldenError::MissingColumn("nope".into())));
    }

    #[test]
    fn malformed_rows_report_their_line() {
        assert_eq!(Golden::parse("a\tb\n1\n"), Err(GoldenError::ColumnCount { line: 2, want: 2, got: 1 }));
        assert_eq!(
            Golden::parse("a\tb\n1\t2\n3\tx\n"),
            Err(GoldenError::BadInt { line: 3, column: "b".into(), cell: "x".into() })
        );
    }
}
