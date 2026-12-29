use std::mem;

use rowan::{GreenNode, GreenNodeBuilder, TextRange, TextSize};

use crate::{SyntaxError, Token, syntax_kind::SyntaxKind as K};

#[derive(Clone, Copy)]
pub(crate) enum Event {
    Start(Option<K>),
    Finish,
    Token(usize),
    Error(usize),
    Tombstone,
}

pub struct Parser<'a> {
    tokens: &'a [Token],
    offsets: Vec<TextSize>,
    pos: usize,
    events: Vec<Event>,
    errors: Vec<SyntaxError>,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(tokens: &'a [Token]) -> Self {
        let mut offsets = Vec::with_capacity(tokens.len() + 1);
        let mut offset = TextSize::from(0);
        offsets.push(offset);
        for token in tokens {
            offset += token.len;
            offsets.push(offset);
        }
        Self {
            tokens,
            offsets,
            pos: 0,
            events: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn kind(&self, n: usize) -> Option<K> {
        self.sig_index(n).map(|i| self.tokens[i].kind)
    }

    fn sig_index(&self, n: usize) -> Option<usize> {
        self.tokens
            .iter()
            .enumerate()
            .skip(self.pos)
            .filter(|(_, token)| !token.kind.is_trivia())
            .nth(n)
            .map(|(i, _)| i)
    }

    fn at(&self, kind: K) -> bool {
        self.kind(0) == Some(kind)
    }

    fn at_eof(&self) -> bool {
        self.kind(0).is_none()
    }

    fn start(&mut self) -> Marker {
        let pos = self.events.len();
        self.events.push(Event::Start(None));
        Marker { pos }
    }

    fn bump(&mut self) -> Option<K> {
        let index = self.sig_index(0)?;
        let kind = self.tokens[index].kind;
        self.events.push(Event::Token(index));
        self.pos = index + 1;
        Some(kind)
    }

    fn eat(&mut self, kind: K) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: K) -> bool {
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

    fn error(&mut self, message: impl Into<String>, range: TextRange) {
        let index = self.errors.len();
        self.errors.push(SyntaxError {
            message: message.into(),
            range,
        });
        self.events.push(Event::Error(index));
    }

    fn current_range(&self) -> TextRange {
        if let Some(index) = self.sig_index(0) {
            TextRange::new(self.offsets[index], self.offsets[index + 1])
        } else {
            TextRange::empty(*self.offsets.last().unwrap_or(&TextSize::from(0)))
        }
    }

    fn position(&self) -> usize {
        self.sig_index(0).unwrap_or(self.tokens.len())
    }

    fn recover_line(&mut self, message: &str, stop_at_brace: bool) {
        let marker = self.start();
        self.error(message, self.current_range());
        let before = self.position();
        while !self.at_eof() && !self.at(K::NEWLINE) && !(stop_at_brace && self.at(K::R_BRACE)) {
            self.bump();
        }
        if self.position() == before && !self.at_eof() && !self.at(K::NEWLINE) {
            self.bump();
        }
        marker.complete(self, K::ERROR);
    }

    fn looks_like_attribute_block(&self) -> bool {
        let Some(mut index) = self.sig_index(0) else {
            return false;
        };
        loop {
            let Some(kind) = self.tokens.get(index).map(|t| t.kind) else {
                return false;
            };
            let is_flag = kind == K::UNTIMED_KW;
            if !is_flag && !matches!(kind, K::BASIC_NAME | K::FREQ_UNIT) {
                return false;
            }
            index = self.next_nontrivia(index + 1);
            if self.tokens.get(index).is_some_and(|t| t.kind == K::L_PAREN) {
                index += 1;
                let mut depth = 1usize;
                while let Some(token) = self.tokens.get(index) {
                    if token.kind == K::NEWLINE {
                        return false;
                    }
                    if !token.kind.is_trivia() {
                        match token.kind {
                            K::L_PAREN => depth += 1,
                            K::R_PAREN => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    index += 1;
                }
                if depth != 0 {
                    return false;
                }
                index = self.next_nontrivia(index + 1);
            } else if !is_flag {
                return false;
            }
            match self.tokens.get(index).map(|t| t.kind) {
                Some(K::L_BRACE) => return true,
                Some(K::COMMA) => {
                    index = self.next_nontrivia(index + 1);
                    while self
                        .tokens
                        .get(index)
                        .is_some_and(|t| t.kind == K::NEWLINE || t.kind.is_trivia())
                    {
                        index += 1;
                    }
                }
                _ => return false,
            }
        }
    }

    fn next_nontrivia(&self, mut index: usize) -> usize {
        while self.tokens.get(index).is_some_and(|t| t.kind.is_trivia()) {
            index += 1;
        }
        index
    }

    fn eat_name(&mut self) -> bool {
        if matches!(
            self.kind(0),
            Some(K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW)
        ) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_pin(&mut self) {
        let marker = self.start();
        self.expect(K::PIN_KW);
        self.parse_port_name();
        let pin_name = self.start();
        if !self.eat_name() {
            self.error(
                "Expected a board pin name (e.g. 'P49' or 'B2').",
                self.current_range(),
            );
        }
        pin_name.complete(self, K::PIN_NAME);

        while self.looks_like_attribute() {
            self.parse_attribute();
        }
        self.parse_semi();
        marker.complete(self, K::PIN);
    }

    fn parse_port_name(&mut self) {
        let marker = self.start();
        if !self.eat_name() {
            self.error("Expected a top-level port name.", self.current_range());
        }
        self.parse_indices();
        while self.eat(K::DOT) {
            if !self.eat_name() {
                self.error(
                    "Expected a struct member name after '.'.",
                    self.current_range(),
                );
                break;
            }
            self.parse_indices();
        }
        marker.complete(self, K::PORT_NAME);
    }

    fn parse_indices(&mut self) {
        while self.at(K::L_BRACKET) {
            let marker = self.start();
            self.bump();
            self.expect(K::INT);
            self.expect(K::R_BRACKET);
            marker.complete(self, K::ARRAY_INDEX);
        }
    }

    fn looks_like_attribute(&self) -> bool {
        self.kind(0) == Some(K::UNTIMED_KW)
            || (matches!(self.kind(0), Some(K::BASIC_NAME | K::FREQ_UNIT))
                && self.kind(1) == Some(K::L_PAREN))
    }

    fn parse_attribute(&mut self) {
        let marker = self.start();
        let is_untimed = self.kind(0) == Some(K::UNTIMED_KW);
        self.eat_name();
        if is_untimed && !self.at(K::L_PAREN) {
            marker.complete(self, K::ATTRIBUTE);
            return;
        }
        self.expect(K::L_PAREN);
        self.parse_attribute_value();
        self.expect(K::R_PAREN);
        marker.complete(self, K::ATTRIBUTE);
    }

    fn parse_attribute_value(&mut self) {
        let marker = self.start();
        if self.at(K::R_PAREN) || self.at(K::NEWLINE) || self.at_eof() {
            self.error(
                "Expected an attribute value inside '(...)'.",
                self.current_range(),
            );
            marker.complete(self, K::ATTRIBUTE_VALUE);
            return;
        }
        // Single numeric / frequency value (preserving FREQUENCY node for compatibility).
        if matches!(self.kind(0), Some(K::INT | K::REAL))
            && matches!(self.kind(1), Some(K::R_PAREN | K::FREQ_UNIT))
            && (self.kind(1) == Some(K::R_PAREN) || self.kind(2) == Some(K::R_PAREN))
        {
            let frequency = self.start();
            self.bump();
            if self.at(K::FREQ_UNIT) {
                self.bump();
                frequency.complete(self, K::FREQUENCY);
            } else {
                frequency.abandon(self);
            }
            marker.complete(self, K::ATTRIBUTE_VALUE);
            return;
        }
        // Single identifier value.
        if matches!(
            self.kind(0),
            Some(K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW)
        ) && self.kind(1) == Some(K::R_PAREN)
        {
            self.bump();
            marker.complete(self, K::ATTRIBUTE_VALUE);
            return;
        }
        // General multi-token attribute argument list (e.g. `ft_clk, min=-4.5ns, max=1.5ns`).
        let mut depth = 0usize;
        while !self.at_eof() && !self.at(K::NEWLINE) {
            match self.kind(0) {
                Some(K::R_PAREN) if depth == 0 => break,
                Some(K::L_PAREN) => {
                    depth += 1;
                    self.bump();
                }
                Some(K::R_PAREN) => {
                    depth = depth.saturating_sub(1);
                    self.bump();
                }
                Some(_) => {
                    self.bump();
                }
                None => break,
            }
        }
        marker.complete(self, K::ATTRIBUTE_VALUE);
    }

    fn parse_semi(&mut self) {
        if self.at(K::NEWLINE) {
            let mut index = self.sig_index(0).unwrap();
            while self
                .tokens
                .get(index)
                .is_some_and(|t| t.kind == K::NEWLINE || t.kind.is_trivia())
            {
                index += 1;
            }
            if self
                .tokens
                .get(index)
                .is_some_and(|t| t.kind == K::SEMICOLON)
            {
                while self.at(K::NEWLINE) {
                    self.bump();
                }
                self.bump();
                return;
            }
            self.bump();
        } else if self.at(K::SEMICOLON) {
            self.bump();
        } else if !self.at_eof() && !self.at(K::R_BRACE) {
            self.error(
                "Expected a newline or ';' after pin constraint.",
                self.current_range(),
            );
            self.recover_line(
                "Unexpected tokens after pin constraint. Place attributes before the end of the line or start a new constraint on the next line.",
                true,
            );
        }
    }

    fn parse_attribute_block(&mut self) {
        let marker = self.start();
        self.parse_attribute();
        while self.eat(K::COMMA) {
            while self.eat(K::NEWLINE) {}
            self.parse_attribute();
        }
        self.expect(K::L_BRACE);
        while !self.at_eof() && !self.at(K::R_BRACE) {
            let before = self.position();
            match self.kind(0) {
                Some(K::NEWLINE) => {
                    self.bump();
                }
                Some(K::PIN_KW) => self.parse_pin(),
                Some(K::CLOCK_GROUP_KW) => self.parse_clock_group(),
                Some(K::NATIVE_BLOCK) => self.parse_native(),
                _ if self.looks_like_attribute_block() => self.parse_attribute_block(),
                _ => self.recover_line(
                    "Unexpected token in attribute block. Expected 'pin', 'clock_group', 'native', or a nested attribute block.",
                    true,
                ),
            }
            debug_assert!(self.at_eof() || self.position() > before);
        }
        self.expect(K::R_BRACE);
        marker.complete(self, K::ATTRIBUTE_BLOCK);
    }

    fn parse_clock_group(&mut self) {
        let marker = self.start();
        self.expect(K::CLOCK_GROUP_KW);
        if !self.eat_name() {
            self.error(
                "expected clock group kind (async, exclusive, or physically_exclusive)",
                self.current_range(),
            );
        }
        if !self.expect(K::L_BRACE) {
            marker.complete(self, K::CLOCK_GROUP);
            return;
        }
        while !self.at_eof() && !self.at(K::R_BRACE) {
            let before = self.position();
            match self.kind(0) {
                Some(K::NEWLINE | K::COMMA | K::SEMICOLON) => {
                    self.bump();
                }
                Some(K::L_PAREN) => {
                    let item = self.start();
                    self.bump();
                    while !self.at_eof() && !self.at(K::R_PAREN) && !self.at(K::R_BRACE) {
                        let inner_before = self.position();
                        match self.kind(0) {
                            Some(K::NEWLINE | K::COMMA) => {
                                self.bump();
                            }
                            Some(K::STRING) => {
                                self.bump();
                            }
                            Some(K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW) => {
                                self.parse_port_name();
                            }
                            _ => {
                                self.error("expected clock name", self.current_range());
                                self.bump();
                            }
                        }
                        debug_assert!(self.at_eof() || self.position() > inner_before);
                    }
                    self.expect(K::R_PAREN);
                    item.complete(self, K::CLOCK_GROUP_ITEM);
                }
                Some(K::STRING) => {
                    let item = self.start();
                    self.bump();
                    item.complete(self, K::CLOCK_GROUP_ITEM);
                }
                Some(K::BASIC_NAME | K::FREQ_UNIT | K::UNTIMED_KW) => {
                    let item = self.start();
                    self.parse_port_name();
                    item.complete(self, K::CLOCK_GROUP_ITEM);
                }
                _ => {
                    self.recover_line(
                        "Unexpected token in 'clock_group' block. Expected a clock name or '(clk1, clk2)' group.",
                        true,
                    );
                }
            }
            debug_assert!(self.at_eof() || self.position() > before);
        }
        self.expect(K::R_BRACE);
        marker.complete(self, K::CLOCK_GROUP);
    }

    fn parse_native(&mut self) {
        let marker = self.start();
        self.expect(K::NATIVE_BLOCK);
        self.expect(K::R_BRACE);
        marker.complete(self, K::NATIVE);
    }

    fn parse_source(&mut self) {
        let marker = self.start();
        while !self.at_eof() {
            let before = self.position();
            match self.kind(0) {
                Some(K::NEWLINE) => {
                    self.bump();
                }
                Some(K::PIN_KW) => self.parse_pin(),
                Some(K::CLOCK_GROUP_KW) => self.parse_clock_group(),
                Some(K::NATIVE_BLOCK) => self.parse_native(),
                _ if self.looks_like_attribute_block() => self.parse_attribute_block(),
                _ => self.recover_line(
                    "Unexpected token at top level. Expected 'pin', 'clock_group', 'native', or an attribute block (e.g. 'STANDARD(LVCMOS33) { ... }').",
                    false,
                ),
            }
            debug_assert!(self.at_eof() || self.position() > before);
        }
        marker.complete(self, K::SOURCE_FILE);
    }

    pub(crate) fn into_events(self) -> (Vec<Event>, Vec<SyntaxError>) {
        (self.events, self.errors)
    }
}

struct Marker {
    pos: usize,
}

impl Marker {
    fn complete(self, parser: &mut Parser<'_>, kind: K) {
        parser.events[self.pos] = Event::Start(Some(kind));
        parser.events.push(Event::Finish);
    }

    fn abandon(self, parser: &mut Parser<'_>) {
        parser.events[self.pos] = Event::Tombstone;
    }
}

pub mod grammar {
    use super::Parser;

    pub(crate) fn source(parser: &mut Parser<'_>) {
        parser.parse_source();
    }
}

pub(crate) fn finish(
    (mut events, errors): (Vec<Event>, Vec<SyntaxError>),
    tokens: &[Token],
    text: &str,
) -> (GreenNode, Vec<SyntaxError>) {
    let mut builder = GreenNodeBuilder::new();
    let mut token_index = 0;
    let mut text_offset = 0usize;
    let mut depth = 0usize;
    for event in &mut events {
        match mem::replace(event, Event::Tombstone) {
            Event::Start(Some(kind)) => {
                if depth > 0 {
                    while tokens
                        .get(token_index)
                        .is_some_and(|token| token.kind.is_trivia())
                    {
                        push_token(
                            &mut builder,
                            tokens,
                            text,
                            &mut token_index,
                            &mut text_offset,
                        );
                    }
                }
                builder.start_node(rowan::SyntaxKind(kind as u16));
                depth += 1;
            }
            Event::Start(None) | Event::Tombstone => {}
            Event::Token(index) => {
                while token_index <= index {
                    push_token(
                        &mut builder,
                        tokens,
                        text,
                        &mut token_index,
                        &mut text_offset,
                    );
                }
            }
            Event::Error(index) => {
                let _ = &errors[index];
            }
            Event::Finish => {
                if depth == 1 {
                    while token_index < tokens.len() {
                        push_token(
                            &mut builder,
                            tokens,
                            text,
                            &mut token_index,
                            &mut text_offset,
                        );
                    }
                }
                builder.finish_node();
                depth -= 1;
            }
        }
    }
    debug_assert_eq!(depth, 0);
    (builder.finish(), errors)
}

fn push_token(
    builder: &mut GreenNodeBuilder<'_>,
    tokens: &[Token],
    text: &str,
    token_index: &mut usize,
    text_offset: &mut usize,
) {
    let token = tokens[*token_index];
    let end = *text_offset + u32::from(token.len) as usize;
    builder.token(
        rowan::SyntaxKind(token.kind as u16),
        &text[*text_offset..end],
    );
    *text_offset = end;
    *token_index += 1;
}
