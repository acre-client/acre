//! Turbine's bracketed node file — `PFileParser` / `NewParser` / `PFileNode`
//! (`types/enums.md` §11.6.2, "The file grammar") — the reader and the
//! `SaveToFile` layout. Not keymap-specific: a document is a list of nodes, a node
//! is a name and an optional child list.
//!
//! Names are carried as Latin-1 `String`s (one char per byte), so any byte a file
//! holds survives a read → write round trip.

/// One `PFileNode`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Node {
    pub name: String,
    pub children: Vec<Node>,
    /// The `#` lines immediately before this node (§11.6.2: consecutive comment
    /// lines attach to the next node), without the `#`.
    pub comments: Vec<String>,
}

impl Node {
    pub fn leaf(name: impl Into<String>) -> Node {
        Node {
            name: name.into(),
            ..Node::default()
        }
    }
    pub fn with(name: impl Into<String>, children: Vec<Node>) -> Node {
        Node {
            name: name.into(),
            children,
            comments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("unterminated quoted token at byte {0}")]
    Unterminated(usize),
    #[error("child list opened at byte {0} is never closed")]
    Unclosed(usize),
    #[error("closer {1:?} at byte {0} does not close the open list")]
    Mismatched(usize, char),
    #[error("a child list at byte {0} has no node name before it")]
    ListWithoutName(usize),
    #[error("empty token at byte {0}")]
    EmptyToken(usize),
}

fn is_separator(b: u8) -> bool {
    matches!(b, b',' | b' ' | b'\t' | b'\r' | b'\n')
}

/// A bare token ends at NUL/EOF or any of `\t \n \r space " # ( ) , [ ] { }`.
fn ends_bare(b: u8) -> bool {
    matches!(
        b,
        0 | b'\t'
            | b'\n'
            | b'\r'
            | b' '
            | b'"'
            | b'#'
            | b'('
            | b')'
            | b','
            | b'['
            | b']'
            | b'{'
            | b'}'
    )
}

fn closer_of(open: u8) -> u8 {
    match open {
        b'[' => b']',
        b'(' => b')',
        _ => b'}',
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    comments: Vec<String>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    /// Separators and `#`-to-end-of-line comments; comments accumulate.
    fn skip(&mut self) {
        while let Some(b) = self.peek() {
            if is_separator(b) {
                self.i += 1;
            } else if b == b'#' {
                let start = self.i + 1;
                while self.peek().is_some_and(|c| c != b'\n' && c != b'\r') {
                    self.i += 1;
                }
                self.comments.push(latin1(&self.s[start..self.i]));
            } else {
                break;
            }
        }
    }

    fn token(&mut self) -> Result<String, ParseError> {
        let at = self.i;
        let mut out = Vec::new();
        if self.peek() == Some(b'"') {
            self.i += 1;
            loop {
                let Some(c) = self.peek() else {
                    return Err(ParseError::Unterminated(at));
                };
                self.i += 1;
                match c {
                    b'\\' => {
                        let Some(e) = self.peek() else {
                            return Err(ParseError::Unterminated(at));
                        };
                        self.i += 1;
                        out.push(e);
                    }
                    b'"' => break,
                    _ => out.push(c),
                }
            }
            return Ok(latin1(&out));
        }
        while let Some(c) = self.peek() {
            if ends_bare(c) {
                break;
            }
            self.i += 1;
            if c == b'\\' {
                if let Some(e) = self.peek() {
                    self.i += 1;
                    out.push(e);
                }
            } else {
                out.push(c);
            }
        }
        if out.is_empty() {
            return Err(ParseError::EmptyToken(at));
        }
        Ok(latin1(&out))
    }

    fn nodes(&mut self, open_at: Option<(usize, u8)>) -> Result<Vec<Node>, ParseError> {
        let mut out = Vec::new();
        loop {
            self.skip();
            match self.peek() {
                None => {
                    return match open_at {
                        None => Ok(out),
                        Some((at, _)) => Err(ParseError::Unclosed(at)),
                    }
                }
                Some(c @ (b']' | b')' | b'}')) => {
                    return match open_at {
                        Some((_, o)) if closer_of(o) == c => {
                            self.i += 1;
                            Ok(out)
                        }
                        _ => Err(ParseError::Mismatched(self.i, c as char)),
                    };
                }
                Some(b'[' | b'(' | b'{') => return Err(ParseError::ListWithoutName(self.i)),
                Some(_) => {
                    let comments = std::mem::take(&mut self.comments);
                    let name = self.token()?;
                    self.skip();
                    let children = match self.peek() {
                        Some(o @ (b'[' | b'(' | b'{')) => {
                            let at = self.i;
                            self.i += 1;
                            self.nodes(Some((at, o)))?
                        }
                        _ => Vec::new(),
                    };
                    out.push(Node {
                        name,
                        children,
                        comments,
                    });
                }
            }
        }
    }
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| char::from(c)).collect()
}

/// `PFileParser::LoadFromFile`'s parse: the document's top-level nodes.
pub fn parse(src: &[u8]) -> Result<Vec<Node>, ParseError> {
    Parser {
        s: src,
        i: 0,
        comments: Vec::new(),
    }
    .nodes(None)
}

/// `PutQuotedString`: a name that is empty or holds any of `TAB SP # ( ) , [ ] { }`
/// is quoted, with `\n \r " \` escaped by a backslash; anything else is bare.
pub fn quoted(name: &str) -> String {
    let needs = name.is_empty()
        || name.chars().any(|c| {
            matches!(
                c,
                '\t' | ' ' | '#' | '(' | ')' | ',' | '[' | ']' | '{' | '}'
            )
        });
    if !needs {
        return name.to_string();
    }
    let mut out = String::from("\"");
    for c in name.chars() {
        if matches!(c, '\n' | '\r' | '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// A node on one line: `name [ child child … ]`.
fn one_line(n: &Node) -> String {
    if n.children.is_empty() {
        return quoted(&n.name);
    }
    let kids: Vec<String> = n.children.iter().map(one_line).collect();
    format!("{} [ {} ]", quoted(&n.name), kids.join(" "))
}

fn depth(n: &Node) -> usize {
    1 + n.children.iter().map(depth).max().unwrap_or(0)
}

/// The line width `CheckWrapTree(node, 0x50, 3)` wraps past.
pub const WRAP_WIDTH: usize = 0x50;
/// `CheckWrapTree`'s third argument, read as the deepest subtree kept on one line.
pub const WRAP_DEPTH: usize = 3;

/// Whether a subtree goes on its own lines with `[`/`]` on theirs.
/// §11.6.2 states the 80-column rule; the depth half is `CheckWrapTree`'s `3`,
/// read against the retail-written witness (every one-line binding is depth 3,
/// every wrapped section depth ≥ 4 — including `ToggleChatEntry`'s, 53 columns).
fn wraps(n: &Node) -> bool {
    !n.children.is_empty() && (one_line(n).chars().count() > WRAP_WIDTH || depth(n) > WRAP_DEPTH)
}

fn emit(n: &Node, level: usize, first: bool, out: &mut String) {
    let ind = "  ".repeat(level);
    for c in &n.comments {
        out.push_str(&ind);
        out.push('#');
        out.push_str(c);
        out.push_str("\r\n");
    }
    if wraps(n) {
        if !first {
            out.push_str("\r\n");
        }
        out.push_str(&ind);
        out.push_str(&quoted(&n.name));
        out.push_str("\r\n");
        out.push_str(&ind);
        out.push_str("[\r\n");
        for (k, c) in n.children.iter().enumerate() {
            emit(c, level + 1, k == 0, out);
        }
        out.push_str(&ind);
        out.push_str("]\r\n");
    } else {
        out.push_str(&ind);
        out.push_str(&one_line(n));
        out.push_str("\r\n");
    }
}

/// `PFileParser::SaveToFile`'s layout: two spaces per level, a wrapped subtree as
/// `name` / `[` / children / `]` each on its own line, a blank line before every
/// wrapped node but its parent's first child, CRLF line ends — all as the
/// retail-written witness has them.
pub fn write(doc: &[Node]) -> String {
    let mut out = String::new();
    for (k, n) in doc.iter().enumerate() {
        emit(n, 0, k == 0, &mut out);
    }
    out
}

/// The text back to bytes (Latin-1, the inverse of the reader's mapping).
pub fn to_bytes(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u32 as u8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grammar_reads_bare_quoted_lists_and_comments() {
        let src = b"# one\r\n#two\r\n\"User Defined Keymap\" [ GUID_SysKeyboard ]\r\nA,B ( c { d } ) \"x\\\"y\" e\\ f";
        let doc = parse(src).unwrap();
        assert_eq!(doc.len(), 5);
        assert_eq!(doc[0].name, "User Defined Keymap");
        assert_eq!(doc[0].comments, vec![" one".to_string(), "two".to_string()]);
        assert_eq!(doc[0].children, vec![Node::leaf("GUID_SysKeyboard")]);
        assert_eq!(doc[1].name, "A");
        assert_eq!(doc[2].name, "B");
        // `c { d }`: a list right after a name is that name's children.
        assert_eq!(doc[2].children.len(), 1);
        assert_eq!(doc[2].children[0].name, "c");
        assert_eq!(doc[2].children[0].children[0].name, "d");
        assert_eq!(doc[3].name, "x\"y");
        assert_eq!(doc[4].name, "e f");
        assert!(parse(b"A [ B").is_err());
        assert!(parse(b"A [ B )").is_err());
        assert!(parse(b"[ B ]").is_err());
        assert!(parse(b"\"open").is_err());
    }

    #[test]
    fn the_writer_quotes_wraps_and_round_trips() {
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("DIK_E"), "DIK_E");
        assert_eq!(quoted("User Defined Keymap"), "\"User Defined Keymap\"");
        let binding = Node::with(
            "SelectionExamine",
            vec![Node::with("", vec![Node::leaf("0"), Node::leaf("DIK_E")])],
        );
        let doc = vec![Node::with(
            "Bindings",
            vec![Node::with("UICommands", vec![binding.clone()])],
        )];
        let text = write(&doc);
        assert_eq!(
            text,
            "Bindings\r\n[\r\n  UICommands\r\n  [\r\n    SelectionExamine [ \"\" [ 0 DIK_E ] ]\r\n  ]\r\n]\r\n"
        );
        assert_eq!(parse(&to_bytes(&text)).unwrap(), doc);
    }
}
