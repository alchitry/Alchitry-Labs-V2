pub mod grammar;

mod event;
pub(crate) mod sink;

use rowan::{TextRange, TextSize};

use crate::{SyntaxError, SyntaxKind, Token};

use self::event::Event;

#[derive(Clone, Copy, Debug, Default)]
pub struct TokenSet(u128);

impl TokenSet {
    pub const fn new(kinds: &[SyntaxKind]) -> Self {
        let mut bits = 0;
        let mut index = 0;
        while index < kinds.len() {
            let kind_index = kinds[index] as u16;
            if kind_index < 128 {
                bits |= 1u128 << kind_index;
            }
            index += 1;
        }
        Self(bits)
    }

    pub const fn contains(self, kind: SyntaxKind) -> bool {
        let index = kind as u16;
        index < 128 && self.0 & (1u128 << index) != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

pub struct Parser<'tokens> {
    tokens: &'tokens [Token],
    text: &'tokens str,
    offsets: Vec<TextSize>,
    pos: usize,
    last_end: Option<TextSize>,
    events: Vec<Event>,
}

impl<'tokens> Parser<'tokens> {
    pub fn new(tokens: &'tokens [Token], text: &'tokens str) -> Self {
        let mut offsets = Vec::with_capacity(tokens.len() + 1);
        let mut offset = TextSize::from(0);
        offsets.push(offset);
        for token in tokens {
            offset += token.len;
            offsets.push(offset);
        }
        Self {
            tokens,
            text,
            offsets,
            pos: 0,
            last_end: None,
            events: Vec::new(),
        }
    }

    pub fn nth(&self, n: usize) -> Option<SyntaxKind> {
        self.nth_index(n).map(|index| self.tokens[index].kind)
    }

    pub fn nth_text(&self, n: usize) -> Option<&'tokens str> {
        let index = self.nth_index(n)?;
        let start = u32::from(self.offsets[index]) as usize;
        let end = u32::from(self.offsets[index + 1]) as usize;
        self.text.get(start..end)
    }

    pub fn nth_skip_nls(&self, n: usize) -> Option<SyntaxKind> {
        self.nth_skip_nls_index(n)
            .map(|index| self.tokens[index].kind)
    }

    pub fn nth_text_skip_nls(&self, n: usize) -> Option<&'tokens str> {
        let index = self.nth_skip_nls_index(n)?;
        let start = u32::from(self.offsets[index]) as usize;
        let end = u32::from(self.offsets[index + 1]) as usize;
        self.text.get(start..end)
    }

    pub fn at_contextual_kw(&self, kw: &str) -> bool {
        self.nth_is_contextual_kw(0, kw)
    }

    pub fn nth_is_contextual_kw(&self, n: usize, kw: &str) -> bool {
        self.nth(n) == Some(SyntaxKind::TYPE_ID) && self.nth_text(n) == Some(kw)
    }

    pub fn nth_skip_nls_is_contextual_kw(&self, n: usize, kw: &str) -> bool {
        self.nth_skip_nls(n) == Some(SyntaxKind::TYPE_ID) && self.nth_text_skip_nls(n) == Some(kw)
    }

    pub fn lookahead(&self) -> impl Iterator<Item = SyntaxKind> + '_ {
        self.tokens[self.pos..]
            .iter()
            .map(|token| token.kind)
            .filter(|kind| !kind.is_trivia())
    }

    pub fn lookahead_tokens(&self) -> impl Iterator<Item = (SyntaxKind, &'tokens str)> + '_ {
        (self.pos..self.tokens.len()).filter_map(|index| {
            let kind = self.tokens[index].kind;
            if kind.is_trivia() {
                return None;
            }
            let start = u32::from(self.offsets[index]) as usize;
            let end = u32::from(self.offsets[index + 1]) as usize;
            Some((kind, self.text.get(start..end).unwrap_or("")))
        })
    }

    pub fn at(&self, kind: SyntaxKind) -> bool {
        self.nth(0) == Some(kind)
    }

    pub fn at_skip_nls(&self, kind: SyntaxKind) -> bool {
        self.nth_skip_nls(0) == Some(kind)
    }

    pub fn at_ts(&self, set: TokenSet) -> bool {
        self.nth(0).is_some_and(|kind| set.contains(kind))
    }

    pub fn position(&self) -> usize {
        self.nth_index(0).unwrap_or(self.tokens.len())
    }

    pub fn assert_progress(&self, before: usize) {
        debug_assert!(
            self.at_eof() || self.position() > before,
            "parser loop made no progress at token index {before}"
        );
    }

    pub fn at_eof(&self) -> bool {
        self.nth(0).is_none()
    }

    pub fn bump(&mut self) -> Option<SyntaxKind> {
        let index = self.nth_index(0)?;
        let kind = self.tokens[index].kind;
        self.events.push(Event::Token(index));
        self.pos = index + 1;
        self.last_end = Some(self.offsets[index + 1]);
        Some(kind)
    }

    pub fn bump_remap(&mut self, remap: SyntaxKind) -> Option<SyntaxKind> {
        let index = self.nth_index(0)?;
        self.events.push(Event::TokenRemap(index, remap));
        self.pos = index + 1;
        self.last_end = Some(self.offsets[index + 1]);
        Some(remap)
    }

    pub fn eat(&mut self, kind: SyntaxKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub fn eat_contextual_kw(&mut self, kw: &str, kind: SyntaxKind) -> bool {
        if self.at_contextual_kw(kw) {
            self.bump_remap(kind);
            true
        } else {
            false
        }
    }

    pub fn expect_contextual_kw(&mut self, kw: &str, kind: SyntaxKind) -> bool {
        if self.eat_contextual_kw(kw, kind) {
            true
        } else {
            self.error(
                format!("expected {}", kind.display_name()),
                self.current_range(),
            );
            false
        }
    }

    pub fn eat_nls(&mut self) {
        while self.eat(SyntaxKind::NEWLINE) {}
    }

    pub fn eat_nls_before(&mut self, kind: SyntaxKind) -> bool {
        if self.at_skip_nls(kind) {
            self.eat_nls();
            true
        } else {
            false
        }
    }

    pub fn expect(&mut self, kind: SyntaxKind) -> bool {
        if self.eat(kind) {
            true
        } else {
            self.error(
                format!("expected {}", kind.display_name()),
                self.current_range(),
            );
            false
        }
    }

    pub fn err_recover(&mut self, message: impl Into<String>, recovery: TokenSet) {
        let marker = self.start();
        self.error(message, self.current_range());
        if !self.at_eof() && !self.at_ts(recovery) {
            loop {
                if self.at_eof() || self.at_ts(recovery) {
                    break;
                }
                self.bump();
            }
        }
        marker.complete(self, SyntaxKind::ERROR);
    }

    pub fn recover_balanced(
        &mut self,
        message: impl Into<String>,
        stop: TokenSet,
        stop_at_newline: bool,
    ) {
        let marker = self.start();
        let start = self.position();
        self.error(message, self.current_range());
        let mut closers = Vec::new();
        let mut brace_depth = 0usize;
        while let Some(kind) = self.nth(0) {
            if stop_at_newline && kind == SyntaxKind::NEWLINE && brace_depth == 0 {
                break;
            }
            if closers.is_empty()
                && (stop.contains(kind)
                    || matches!(
                        kind,
                        SyntaxKind::MODULE_KW
                            | SyntaxKind::GLOBAL_KW
                            | SyntaxKind::TESTBENCH_KW
                            | SyntaxKind::R_PAREN
                            | SyntaxKind::R_BRACKET
                            | SyntaxKind::R_BRACE
                    ))
            {
                break;
            }

            match kind {
                SyntaxKind::L_PAREN => closers.push(SyntaxKind::R_PAREN),
                SyntaxKind::HASH_PAREN => closers.push(SyntaxKind::R_PAREN),
                SyntaxKind::HASH_BRACKET => closers.push(SyntaxKind::R_BRACKET),
                SyntaxKind::L_BRACKET => closers.push(SyntaxKind::R_BRACKET),
                SyntaxKind::L_BRACE | SyntaxKind::C_OPEN | SyntaxKind::X_OPEN => {
                    closers.push(SyntaxKind::R_BRACE);
                    brace_depth += 1;
                }
                SyntaxKind::R_PAREN | SyntaxKind::R_BRACKET | SyntaxKind::R_BRACE => {
                    if closers.last() == Some(&kind) {
                        closers.pop();
                        if kind == SyntaxKind::R_BRACE {
                            brace_depth = brace_depth.saturating_sub(1);
                        }
                    } else {
                        break;
                    }
                }
                _ => {}
            }
            self.bump();
        }
        if self.position() == start {
            marker.abandon(self);
        } else {
            marker.complete(self, SyntaxKind::ERROR);
        }
    }

    pub fn expect_close(&mut self, kind: SyntaxKind, extra_stop: TokenSet) -> bool {
        if self.eat(kind) {
            return true;
        }

        let stop = extra_stop.union(TokenSet::new(&[
            kind,
            SyntaxKind::MODULE_KW,
            SyntaxKind::GLOBAL_KW,
            SyntaxKind::TESTBENCH_KW,
        ]));
        self.recover_balanced(format!("expected {}", kind.display_name()), stop, true);
        self.eat(kind)
    }

    pub fn start(&mut self) -> Marker {
        let pos = self.events.len();
        self.events.push(Event::Start {
            kind: None,
            forward_parent: None,
        });
        Marker { pos }
    }

    pub fn error(&mut self, message: impl Into<String>, range: TextRange) {
        if self.events.iter().any(
            |event| matches!(event, Event::Error(error) if error.range.start() == range.start()),
        ) {
            return;
        }
        self.events.push(Event::Error(SyntaxError {
            message: message.into(),
            range,
        }));
    }

    pub fn error_range(&mut self, message: impl Into<String>, range: TextRange) {
        self.error(message, range);
    }

    pub fn current_offset(&self) -> TextSize {
        self.nth_index(0)
            .map(|index| self.offsets[index])
            .unwrap_or_else(|| *self.offsets.last().unwrap())
    }

    pub fn last_end(&self) -> Option<TextSize> {
        self.last_end
    }

    pub(crate) fn into_events(self) -> Vec<Event> {
        self.events
    }

    pub fn current_range(&self) -> TextRange {
        if let Some(index) = self.nth_index(0) {
            TextRange::new(self.offsets[index], self.offsets[index + 1])
        } else {
            TextRange::empty(self.current_offset())
        }
    }

    fn nth_index(&self, n: usize) -> Option<usize> {
        let mut remaining = n;
        for (index, token) in self.tokens.iter().enumerate().skip(self.pos) {
            if token.kind.is_trivia() {
                continue;
            }
            if remaining == 0 {
                return Some(index);
            }
            remaining -= 1;
        }
        None
    }

    fn nth_skip_nls_index(&self, n: usize) -> Option<usize> {
        let mut remaining = n;
        for (index, token) in self.tokens.iter().enumerate().skip(self.pos) {
            if token.kind.is_trivia() || token.kind == SyntaxKind::NEWLINE {
                continue;
            }
            if remaining == 0 {
                return Some(index);
            }
            remaining -= 1;
        }
        None
    }
}

pub struct Marker {
    pos: usize,
}

impl Marker {
    pub fn complete(self, parser: &mut Parser<'_>, kind: SyntaxKind) -> CompletedMarker {
        match &mut parser.events[self.pos] {
            Event::Start { kind: slot, .. } => *slot = Some(kind),
            _ => panic!("marker does not refer to a start event"),
        }
        parser.events.push(Event::Finish);
        CompletedMarker { pos: self.pos }
    }

    pub fn abandon(self, parser: &mut Parser<'_>) {
        parser.events[self.pos] = Event::Tombstone;
    }
}

pub struct CompletedMarker {
    pos: usize,
}

impl CompletedMarker {
    pub fn precede(self, parser: &mut Parser<'_>) -> Marker {
        let marker = parser.start();
        let distance = marker.pos - self.pos;
        match &mut parser.events[self.pos] {
            Event::Start { forward_parent, .. } => *forward_parent = Some(distance),
            _ => panic!("completed marker does not refer to a start event"),
        }
        marker
    }
}
