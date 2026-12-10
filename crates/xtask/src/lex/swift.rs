// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::{Cursor, Lexed, Lexer, Tok, is_ident_continue, is_ident_start};

const MAX_NESTING: usize = 64;

pub(crate) fn lex_swift(text: &str) -> Lexed {
    let text = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut lexer = Lexer {
        cur: Cursor::new(&text),
        out: Lexed::default(),
    };
    lexer.swift();
    lexer.out
}

#[derive(Clone, Copy)]
enum Frame {
    Code {
        parens: u32,
    },
    Str {
        hashes: usize,
        multiline: bool,
        line: u32,
    },
}

struct State {
    stack: Vec<Frame>,
}

impl State {
    fn interpolating(&self) -> bool {
        self.stack.len() > 1
    }

    fn adjust_parens(&mut self, delta: i32) {
        if let Some(Frame::Code { parens }) = self.stack.last_mut() {
            *parens = parens.saturating_add_signed(delta);
        }
    }
}

impl Lexer {
    fn swift(&mut self) {
        let mut state = State {
            stack: vec![Frame::Code { parens: 0 }],
        };
        if self.cur.run_of('#') == 1 && self.cur.peek(1) == Some('!') {
            self.skip_line();
        }
        while self.cur.peek(0).is_some() {
            let proceed = match state.stack.last().copied() {
                Some(Frame::Str {
                    hashes,
                    multiline,
                    line,
                }) => self.string_step(&mut state, hashes, multiline, line),
                _ => self.code_step(&mut state),
            };
            if !proceed {
                return;
            }
        }
        for frame in &state.stack {
            if let Frame::Str { line, .. } = frame {
                self.uncertain(*line);
            }
        }
    }

    fn uncertain(&mut self, line: u32) {
        if self.out.uncertain.last() != Some(&line) {
            self.out.uncertain.push(line);
        }
    }

    fn open(&mut self, state: &mut State, frame: Frame, line: u32) -> bool {
        if state.stack.len() >= MAX_NESTING {
            self.uncertain(line);
            return false;
        }
        state.stack.push(frame);
        true
    }

    fn skip_line(&mut self) {
        while self.cur.peek(0).is_some_and(|c| c != '\n') {
            self.cur.bump();
        }
    }

    fn give_up_on_line(&mut self, line: u32) {
        self.uncertain(line);
        self.skip_line();
        self.push(Tok::Other, line);
    }

    fn slash(&mut self, line: u32) {
        let spaced = |c: Option<char>| matches!(c, Some(' ' | '\t'));
        let before = self.cur.pos.checked_sub(1).and_then(|at| self.cur.at(at));
        let width = if self.cur.peek(1) == Some('=') { 2 } else { 1 };
        if !(spaced(before) && spaced(self.cur.peek(width)))
            && self.out.bare_slash.last() != Some(&line)
        {
            self.out.bare_slash.push(line);
        }
        self.cur.skip(width);
        self.push(Tok::Other, line);
    }

    fn code_step(&mut self, state: &mut State) -> bool {
        let Some(c) = self.cur.peek(0) else {
            return true;
        };
        let line = self.cur.line();
        match c {
            '/' if self.cur.peek(1) == Some('/') => self.line_comment(line),
            '/' if self.cur.peek(1) == Some('*') => self.block_comment(line),
            '/' => self.slash(line),
            '`' => self.backtick(line),
            '#' => return self.hash(state, line),
            '"' => return self.open_string(state, 0, line),
            ')' if state.interpolating()
                && matches!(state.stack.last(), Some(Frame::Code { parens: 0 })) =>
            {
                self.cur.bump();
                state.stack.pop();
            }
            c if c.is_whitespace() => {
                self.cur.bump();
            }
            c if is_ident_start(c) || c.is_ascii_digit() => {
                while self.cur.peek(0).is_some_and(is_ident_continue) {
                    self.cur.bump();
                }
                self.push(Tok::Other, line);
            }
            c => {
                self.cur.bump();
                match c {
                    '(' => state.adjust_parens(1),
                    ')' => state.adjust_parens(-1),
                    _ => {}
                }
                self.push(Tok::Other, line);
            }
        }
        true
    }

    fn backtick(&mut self, line: u32) {
        let mut at = 1;
        loop {
            match self.cur.peek(at) {
                Some('`') => {
                    self.cur.skip(at + 1);
                    self.push(Tok::Other, line);
                    return;
                }
                None | Some('\n') => return self.give_up_on_line(line),
                Some(_) => at += 1,
            }
        }
    }

    fn hash(&mut self, state: &mut State, line: u32) -> bool {
        let hashes = self.cur.run_of('#');
        match self.cur.peek(hashes) {
            Some('"') => self.open_string(state, hashes, line),
            Some('/') => self.regex(hashes, line),
            Some(c) if hashes == 1 && is_ident_start(c) => {
                self.cur.bump();
                while self.cur.peek(0).is_some_and(is_ident_continue) {
                    self.cur.bump();
                }
                self.push(Tok::Other, line);
                true
            }
            _ => {
                self.give_up_on_line(line);
                true
            }
        }
    }

    fn open_string(&mut self, state: &mut State, hashes: usize, line: u32) -> bool {
        let multiline =
            self.cur.peek(hashes + 1) == Some('"') && self.cur.peek(hashes + 2) == Some('"');
        let quotes = if multiline { 3 } else { 1 };
        self.cur.skip(hashes + quotes);
        self.push(Tok::Other, line);
        self.open(
            state,
            Frame::Str {
                hashes,
                multiline,
                line,
            },
            line,
        )
    }

    fn string_step(
        &mut self,
        state: &mut State,
        hashes: usize,
        multiline: bool,
        opened: u32,
    ) -> bool {
        let quotes = if multiline { 3 } else { 1 };
        let line = self.cur.line();
        match self.cur.peek(0) {
            Some('\n') if !multiline => {
                self.uncertain(opened);
                state.stack.pop();
            }
            Some('"')
                if (0..quotes).all(|k| self.cur.peek(k) == Some('"'))
                    && (quotes..quotes + hashes).all(|k| self.cur.peek(k) == Some('#')) =>
            {
                self.cur.skip(quotes + hashes);
                state.stack.pop();
                self.push(Tok::Other, opened);
            }
            Some('\\') if (1..=hashes).all(|k| self.cur.peek(k) == Some('#')) => {
                let escaped = self.cur.peek(hashes + 1);
                if escaped == Some('(') {
                    self.cur.skip(hashes + 2);
                    return self.open(state, Frame::Code { parens: 0 }, line);
                }
                if !multiline && escaped == Some('\n') {
                    self.cur.skip(hashes + 1);
                } else {
                    self.cur.skip(hashes + 2);
                }
            }
            _ => {
                self.cur.bump();
            }
        }
        true
    }

    fn regex(&mut self, hashes: usize, line: u32) -> bool {
        if let Some(len) = self.regex_len(hashes) {
            self.cur.skip(len);
            self.push(Tok::Other, line);
            return true;
        }
        let multiline = self.multiline_opener(hashes);
        self.give_up_on_line(line);
        !multiline
    }

    fn multiline_opener(&self, hashes: usize) -> bool {
        let mut at = hashes + 1;
        while matches!(self.cur.peek(at), Some(' ' | '\t')) {
            at += 1;
        }
        self.cur.peek(at) == Some('\n')
    }

    fn regex_len(&self, hashes: usize) -> Option<usize> {
        let multiline = self.multiline_opener(hashes);
        let mut at = hashes + 1;
        loop {
            match self.cur.peek(at)? {
                '\n' if !multiline => return None,
                '\\' => {
                    if !multiline && self.cur.peek(at + 1).is_none_or(|next| next == '\n') {
                        return None;
                    }
                    at += 2;
                }
                '/' if (1..=hashes).all(|k| self.cur.peek(at + k) == Some('#')) => {
                    return Some(at + 1 + hashes);
                }
                _ => at += 1,
            }
        }
    }
}
