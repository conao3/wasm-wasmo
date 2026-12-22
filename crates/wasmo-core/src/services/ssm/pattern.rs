use std::fmt::Write;

use regex_lite::Regex;

const MAX_PATTERN_DEPTH: usize = 128;

#[derive(Debug, Clone)]
enum ClassItem {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

#[derive(Debug, Clone)]
enum Node {
    Char(char),
    Any,
    Class(Vec<ClassItem>, bool),
    Start,
    End,
    WordBoundary(bool),
    Alt(Vec<Vec<Node>>),
    Repeat {
        node: Box<Node>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
}

#[derive(Debug, Clone)]
pub struct Pattern {
    regex: Regex,
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
    source: &'a str,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn fail<T>(&self, why: &str) -> Result<T, String> {
        Err(format!("{why} near index {} in {}", self.pos, self.source))
    }

    fn alternation(&mut self) -> Result<Vec<Vec<Node>>, String> {
        let mut alts = vec![self.sequence()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            alts.push(self.sequence()?);
        }
        Ok(alts)
    }

    fn sequence(&mut self) -> Result<Vec<Node>, String> {
        let mut seq = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            seq.push(self.quantified(atom)?);
        }
        Ok(seq)
    }

    fn quantified(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') if self.brace_ahead() => {
                self.pos += 1;
                let min = self.number().ok_or_else(|| {
                    format!(
                        "Illegal repetition range near index {} in {}",
                        self.pos, self.source
                    )
                })?;
                let max = if self.peek() == Some(',') {
                    self.pos += 1;
                    if self.peek() == Some('}') {
                        None
                    } else {
                        Some(self.number().ok_or_else(|| {
                            format!(
                                "Illegal repetition range near index {} in {}",
                                self.pos, self.source
                            )
                        })?)
                    }
                } else {
                    Some(min)
                };
                if self.peek() != Some('}') {
                    return self.fail("Unclosed counted closure");
                }
                if max.is_some_and(|m| m < min) {
                    return self.fail("Illegal repetition range");
                }
                (min, max)
            }
            _ => return Ok(atom),
        };
        if matches!(atom, Node::Start | Node::End | Node::WordBoundary(_)) {
            return self.fail("Dangling meta character");
        }
        self.pos += 1;
        let greedy = if self.peek() == Some('?') {
            self.pos += 1;
            false
        } else {
            if self.peek() == Some('+') {
                self.pos += 1;
            }
            true
        };
        if matches!(self.peek(), Some('*' | '+' | '?')) {
            return self.fail("Dangling meta character");
        }
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn brace_ahead(&self) -> bool {
        let rest: String = self.chars[self.pos + 1..].iter().collect();
        let Some(end) = rest.find('}') else {
            return false;
        };
        let body = &rest[..end];
        !body.is_empty()
            && body.chars().all(|c| c.is_ascii_digit() || c == ',')
            && body.matches(',').count() <= 1
            && !body.starts_with(',')
    }

    fn number(&mut self) -> Option<usize> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        let digits: String = self.chars[start..self.pos].iter().collect();
        digits.parse().ok()
    }

    fn atom(&mut self) -> Result<Node, String> {
        match self.next() {
            Some('^') => Ok(Node::Start),
            Some('$') => Ok(Node::End),
            Some('.') => Ok(Node::Any),
            Some('(') => {
                if self.depth >= MAX_PATTERN_DEPTH {
                    return self.fail("Pattern exceeds maximum group nesting depth");
                }
                if self.peek() == Some('?') {
                    self.pos += 1;
                    if self.next() != Some(':') {
                        return self.fail("Unknown group type");
                    }
                }
                self.depth += 1;
                let alts = self.alternation()?;
                self.depth -= 1;
                if self.next() != Some(')') {
                    return self.fail("Unclosed group");
                }
                Ok(Node::Alt(alts))
            }
            Some('[') => self.class(),
            Some('\\') => self.escape(),
            Some(c @ ('*' | '+' | '?')) => self.fail(&format!("Dangling meta character '{c}'")),
            Some(c) => Ok(Node::Char(c)),
            None => self.fail("Unexpected end"),
        }
    }

    fn escape(&mut self) -> Result<Node, String> {
        Ok(match self.next() {
            Some('b') => Node::WordBoundary(true),
            Some('B') => Node::WordBoundary(false),
            Some('A') => Node::Start,
            Some('z' | 'Z') => Node::End,
            _ => {
                self.pos -= 1;
                match self.class_escape()? {
                    ClassItem::Range(a, b) if a == b => Node::Char(a),
                    item => Node::Class(vec![item], false),
                }
            }
        })
    }

    fn class_escape(&mut self) -> Result<ClassItem, String> {
        let c = match self.next() {
            Some(c) => c,
            None => return self.fail("Unexpected internal error"),
        };
        let item = |c| ClassItem::Range(c, c);
        Ok(match c {
            'd' => ClassItem::Digit(false),
            'D' => ClassItem::Digit(true),
            'w' => ClassItem::Word(false),
            'W' => ClassItem::Word(true),
            's' => ClassItem::Space(false),
            'S' => ClassItem::Space(true),
            'n' => item('\n'),
            't' => item('\t'),
            'r' => item('\r'),
            'f' => item('\u{c}'),
            c if c.is_ascii_alphanumeric() => {
                return self.fail(&format!("Illegal/unsupported escape sequence \\{c}"));
            }
            c => item(c),
        })
    }

    fn class(&mut self) -> Result<Node, String> {
        let negated = self.peek() == Some('^');
        if negated {
            self.pos += 1;
        }
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let c = match self.next() {
                Some(c) => c,
                None => return self.fail("Unclosed character class"),
            };
            if c == ']' && !first {
                break;
            }
            first = false;
            let lo = if c == '\\' {
                match self.class_escape()? {
                    ClassItem::Range(a, _) => a,
                    other => {
                        items.push(other);
                        continue;
                    }
                }
            } else {
                c
            };
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|c| *c != ']') {
                self.pos += 1;
                let hi = match self.next() {
                    Some('\\') => match self.class_escape()? {
                        ClassItem::Range(a, _) => a,
                        _ => return self.fail("Illegal character range"),
                    },
                    Some(h) => h,
                    None => return self.fail("Unclosed character class"),
                };
                if hi < lo {
                    return self.fail("Illegal character range");
                }
                items.push(ClassItem::Range(lo, hi));
            } else {
                items.push(ClassItem::Range(lo, lo));
            }
        }
        Ok(Node::Class(items, negated))
    }
}

fn push_escaped_char(out: &mut String, c: char) {
    match c {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{c}' => out.push_str("\\f"),
        '\0' => out.push_str("\\x00"),
        '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' => {
            out.push('\\');
            out.push(c);
        }
        _ => out.push(c),
    }
}

fn push_class_char(out: &mut String, c: char) {
    match c {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{c}' => out.push_str("\\f"),
        '\0' => out.push_str("\\x00"),
        '\\' | '[' | ']' | '-' | '^' | '&' | '~' => {
            out.push('\\');
            out.push(c);
        }
        _ => out.push(c),
    }
}

fn emit_node(node: &Node, out: &mut String) {
    match node {
        Node::Char(c) => push_escaped_char(out, *c),
        Node::Any => out.push('.'),
        Node::Start => out.push_str("\\A"),
        Node::End => out.push_str("\\z"),
        Node::WordBoundary(true) => out.push_str("\\b"),
        Node::WordBoundary(false) => out.push_str("\\B"),
        Node::Class(items, neg) => {
            out.push('[');
            if *neg {
                out.push('^');
            }
            for item in items {
                match *item {
                    ClassItem::Range(lo, hi) if lo == hi => push_class_char(out, lo),
                    ClassItem::Range(lo, hi) => {
                        push_class_char(out, lo);
                        out.push('-');
                        push_class_char(out, hi);
                    }
                    ClassItem::Digit(false) => out.push_str("\\d"),
                    ClassItem::Digit(true) => out.push_str("\\D"),
                    ClassItem::Word(false) => out.push_str("\\w"),
                    ClassItem::Word(true) => out.push_str("\\W"),
                    ClassItem::Space(false) => out.push_str("\\s"),
                    ClassItem::Space(true) => out.push_str("\\S"),
                }
            }
            out.push(']');
        }
        Node::Alt(alts) => {
            out.push_str("(?:");
            for (i, seq) in alts.iter().enumerate() {
                if i > 0 {
                    out.push('|');
                }
                for n in seq {
                    emit_node(n, out);
                }
            }
            out.push(')');
        }
        Node::Repeat {
            node,
            min,
            max,
            greedy,
        } => {
            out.push_str("(?:");
            emit_node(node, out);
            out.push(')');
            match (*min, *max) {
                (0, None) => out.push('*'),
                (1, None) => out.push('+'),
                (0, Some(1)) => out.push('?'),
                (m, Some(n)) if m == n => {
                    let _ = write!(out, "{{{m}}}");
                }
                (m, None) => {
                    let _ = write!(out, "{{{m},}}");
                }
                (m, Some(n)) => {
                    let _ = write!(out, "{{{m},{n}}}");
                }
            }
            if !greedy {
                out.push('?');
            }
        }
    }
}

impl Pattern {
    pub fn compile(source: &str) -> Result<Self, String> {
        let mut parser = Parser {
            chars: source.chars().collect(),
            pos: 0,
            depth: 0,
            source,
        };
        let alts = parser.alternation()?;
        if parser.pos < parser.chars.len() {
            return parser.fail("Unmatched closing ')'");
        }
        let mut rendered = String::from("\\A");
        emit_node(&Node::Alt(alts), &mut rendered);
        rendered.push_str("\\z");
        let regex = Regex::new(&rendered).map_err(|e| format!("Invalid pattern: {e}"))?;
        Ok(Self { regex })
    }

    pub fn full_match(&self, text: &str) -> bool {
        self.regex.is_match(text)
    }
}

#[cfg(test)]
mod tests {
    use super::Pattern;

    fn full(p: &str, s: &str) -> bool {
        Pattern::compile(p).unwrap().full_match(s)
    }

    #[test]
    fn literals_classes_and_anchors() {
        assert!(full("^\\d+$", "12345"));
        assert!(!full("^\\d+$", "12a45"));
        assert!(full("\\d+", "42"));
        assert!(!full("\\d+", "42x"));
        assert!(full("[a-zA-Z_][\\w-]*", "Abc-def_1"));
        assert!(!full("[^0-9]+", "ab3"));
        assert!(full("a.c", "abc"));
        assert!(full("[-a]+", "a-a"));
        assert!(full("\\.", "."));
    }

    #[test]
    fn groups_alternation_and_counts() {
        assert!(full("(dev|prd)-[0-9]{2,3}", "prd-123"));
        assert!(!full("(dev|prd)-[0-9]{2,3}", "prd-1234"));
        assert!(full("(?:ab)+c?", "ababab"));
        assert!(full("(a|ab)(c|bcd)(d*)", "abcd"));
        assert!(full("x{3}", "xxx"));
        assert!(full("x{2,}", "xxxxx"));
        assert!(!full("x{2,}", "x"));
        assert!(full("(a*)*b", "aaab"));
        assert!(full(".*?end", "the end"));
        assert!(full("a{,", "a{,"));
    }

    #[test]
    fn long_inputs_and_redos_patterns_finish_in_linear_time() {
        let text = "a".repeat(8192);
        assert!(full("^[a-z]*$", &text));
        assert!(full(".+", &text));
        assert!(!full("(a+)+b", &"a".repeat(100)));
        assert!(full("(ab)+", &"ab".repeat(4096)));
    }

    #[test]
    fn rejects_invalid_and_overly_nested_patterns() {
        for p in ["(", "[a-", "*a", "a**", "\\q", "a)", "[z-a]", "x{3,1}"] {
            assert!(Pattern::compile(p).is_err(), "{p}");
        }
        let deep = format!("{}a{}", "(".repeat(200), ")".repeat(200));
        assert!(Pattern::compile(&deep).is_err());
    }
}
