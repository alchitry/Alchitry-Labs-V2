use std::mem;

use rowan::{GreenNode, GreenNodeBuilder, SyntaxKind as RowanSyntaxKind};

use crate::{SyntaxError, SyntaxKind, Token};

use super::event::Event;

pub(crate) fn finish(
    mut events: Vec<Event>,
    tokens: &[Token],
    text: &str,
) -> (GreenNode, Vec<SyntaxError>) {
    let mut builder = GreenNodeBuilder::new();
    let mut errors = Vec::new();
    let mut token_index = 0;
    let mut text_offset = 0;
    let mut depth = 0;

    for event_index in 0..events.len() {
        let event = mem::replace(&mut events[event_index], Event::Tombstone);
        match event {
            Event::Start {
                kind: Some(kind),
                forward_parent,
            } => {
                let mut kinds = vec![kind];
                let mut forward_parent = forward_parent;
                let mut parent_index = event_index;
                while let Some(distance) = forward_parent {
                    parent_index += distance;
                    match mem::replace(&mut events[parent_index], Event::Tombstone) {
                        Event::Start {
                            kind: Some(kind),
                            forward_parent: next,
                        } => {
                            kinds.push(kind);
                            forward_parent = next;
                        }
                        _ => break,
                    }
                }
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
                            None,
                        );
                    }
                }
                for kind in kinds.into_iter().rev() {
                    builder.start_node(to_raw(kind));
                    depth += 1;
                }
            }
            Event::Start { kind: None, .. } | Event::Tombstone => {}
            Event::Token(index) => {
                while token_index <= index {
                    push_token(
                        &mut builder,
                        tokens,
                        text,
                        &mut token_index,
                        &mut text_offset,
                        None,
                    );
                }
            }
            Event::TokenRemap(index, remap_kind) => {
                while token_index < index {
                    push_token(
                        &mut builder,
                        tokens,
                        text,
                        &mut token_index,
                        &mut text_offset,
                        None,
                    );
                }
                if token_index == index {
                    push_token(
                        &mut builder,
                        tokens,
                        text,
                        &mut token_index,
                        &mut text_offset,
                        Some(remap_kind),
                    );
                }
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
                            None,
                        );
                    }
                }
                builder.finish_node();
                depth -= 1;
            }
            Event::Error(error) => errors.push(error),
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
    remap: Option<SyntaxKind>,
) {
    let token = tokens[*token_index];
    let len = u32::from(token.len) as usize;
    let end = *text_offset + len;
    builder.token(
        to_raw(remap.unwrap_or(token.kind)),
        &text[*text_offset..end],
    );
    *text_offset = end;
    *token_index += 1;
}

fn to_raw(kind: SyntaxKind) -> RowanSyntaxKind {
    RowanSyntaxKind(kind as u16)
}
