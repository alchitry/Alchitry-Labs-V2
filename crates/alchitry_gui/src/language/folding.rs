use gpui_kit::base::input::FoldRange;

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn line_for_offset(starts: &[usize], offset: usize) -> usize {
    match starts.binary_search(&offset) {
        Ok(line) => line,
        Err(next) => next.saturating_sub(1),
    }
}

pub(super) struct LucidFoldTracker {
    brace_stack: Vec<usize>,
    // Each paren entry is `(start_line, is_foldable)`.
    paren_stack: Vec<(usize, bool)>,
    folds: Vec<FoldRange>,
    line: usize,
    in_module_header: bool,
    prev_sig_kind: Option<lucid_syntax::SyntaxKind>,
}

impl LucidFoldTracker {
    pub(super) fn new() -> Self {
        Self {
            brace_stack: Vec::new(),
            paren_stack: Vec::new(),
            folds: Vec::new(),
            line: 0,
            in_module_header: false,
            prev_sig_kind: None,
        }
    }

    #[inline]
    pub(super) fn feed(&mut self, kind: lucid_syntax::SyntaxKind, slice: &str) {
        use lucid_syntax::SyntaxKind as Kind;

        let start_line = self.line;
        match kind {
            Kind::NEWLINE => {
                self.line += 1;
                return;
            }
            Kind::WHITESPACE | Kind::COMMENT => {
                return;
            }
            Kind::BLOCK_COMMENT => {
                let newlines = slice.bytes().filter(|&b| b == b'\n').count();
                if newlines >= 2 {
                    self.folds
                        .push(FoldRange::new(start_line, start_line + newlines));
                }
                self.line += newlines;
                return;
            }
            Kind::MODULE_KW | Kind::TESTBENCH_KW | Kind::GLOBAL_KW | Kind::HLS_KW => {
                self.in_module_header = true;
            }
            Kind::TYPE_ID if self.brace_stack.is_empty() && slice == "hls" => {
                self.in_module_header = true;
            }
            Kind::L_BRACE => {
                self.in_module_header = false;
                self.brace_stack.push(start_line);
            }
            Kind::C_OPEN | Kind::X_OPEN => {
                self.brace_stack.push(start_line);
            }
            Kind::R_BRACE => {
                if let Some(open_line) = self.brace_stack.pop()
                    && start_line.saturating_sub(open_line) >= 2
                {
                    self.folds.push(FoldRange::new(open_line, start_line));
                }
            }
            Kind::HASH_PAREN => {
                // Parameter list `#(...)`
                self.paren_stack.push((start_line, true));
            }
            Kind::L_PAREN => {
                // Top-level module/testbench port list `(...)` is foldable immediately;
                // nested parens inside `#(...)` are not. Instantiation connection lists
                // `(...)` become foldable once a `.port(...)` or `#PARAM(...)` is seen.
                let is_port_list = self.in_module_header && self.paren_stack.is_empty();
                self.paren_stack.push((start_line, is_port_list));
            }
            Kind::DOT | Kind::HASH => {
                if matches!(self.prev_sig_kind, Some(Kind::L_PAREN | Kind::COMMA))
                    && let Some(top) = self.paren_stack.last_mut()
                {
                    top.1 = true;
                }
            }
            Kind::R_PAREN => {
                if let Some((open_line, foldable)) = self.paren_stack.pop()
                    && foldable
                    && start_line > open_line
                {
                    self.folds.push(FoldRange::new(open_line, start_line));
                }
            }
            _ => {}
        }
        self.prev_sig_kind = Some(kind);
    }

    pub(super) fn finish(mut self) -> Vec<FoldRange> {
        self.folds.sort_by_key(|fold| fold.start_line);
        self.folds.dedup_by_key(|fold| fold.start_line);
        self.folds
    }
}

pub(super) fn lucid_fold_ranges(text: &str) -> Vec<FoldRange> {
    let mut tracker = LucidFoldTracker::new();
    let mut offset = 0usize;
    for token in lucid_syntax::lex(text) {
        let len = u32::from(token.len) as usize;
        let start = offset;
        offset += len;
        tracker.feed(token.kind, &text[start..offset]);
    }
    tracker.finish()
}

pub(super) fn acf_fold_ranges(text: &str) -> Vec<FoldRange> {
    use acf_syntax::SyntaxKind as Kind;
    let starts = line_starts(text);
    let mut offset = 0;
    let mut stack: Vec<usize> = Vec::new();
    let mut folds = Vec::new();
    for token in acf_syntax::lex(text) {
        let len = u32::from(token.len) as usize;
        let start = offset;
        offset += len;
        match token.kind {
            Kind::L_BRACE => stack.push(line_for_offset(&starts, start)),
            Kind::R_BRACE => {
                if let Some(start_line) = stack.pop() {
                    let end_line = line_for_offset(&starts, start);
                    if end_line.saturating_sub(start_line) >= 2 {
                        folds.push(FoldRange::new(start_line, end_line));
                    }
                }
            }
            Kind::BLOCK_COMMENT => {
                let start_line = line_for_offset(&starts, start);
                let end_line = line_for_offset(&starts, offset.saturating_sub(1));
                if end_line.saturating_sub(start_line) >= 2 {
                    folds.push(FoldRange::new(start_line, end_line));
                }
            }
            _ => {}
        }
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}

pub(super) fn sv_fold_ranges(text: &str) -> Vec<FoldRange> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SvBlock {
        Brace,
        Begin,
        Module,
        Function,
        Task,
        Generate,
        Case,
    }
    let starts = line_starts(text);
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut stack: Vec<(SvBlock, usize)> = Vec::new();
    let mut folds = Vec::new();
    while index < bytes.len() {
        if bytes[index..].starts_with(b"//") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            let start_line = line_for_offset(&starts, index);
            index += 2;
            while index < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            let end_line = line_for_offset(&starts, index.saturating_sub(1));
            if end_line.saturating_sub(start_line) >= 2 {
                folds.push(FoldRange::new(start_line, end_line));
            }
            continue;
        }
        if bytes[index] == b'"' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            continue;
        }
        if bytes[index] == b'{' {
            stack.push((SvBlock::Brace, line_for_offset(&starts, index)));
            index += 1;
            continue;
        }
        if bytes[index] == b'}' {
            if let Some(pos) = stack.iter().rposition(|(kind, _)| *kind == SvBlock::Brace) {
                let (_, start_line) = stack.remove(pos);
                let end_line = line_for_offset(&starts, index);
                if end_line.saturating_sub(start_line) >= 2 {
                    folds.push(FoldRange::new(start_line, end_line));
                }
            }
            index += 1;
            continue;
        }
        if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
            let word_start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            let word = &text[word_start..index];
            let line = line_for_offset(&starts, word_start);
            let close_block = |stack: &mut Vec<(SvBlock, usize)>,
                               target: SvBlock,
                               end_line: usize,
                               folds: &mut Vec<FoldRange>| {
                if let Some(pos) = stack.iter().rposition(|(kind, _)| *kind == target) {
                    let (_, start_line) = stack.remove(pos);
                    if end_line.saturating_sub(start_line) >= 2 {
                        folds.push(FoldRange::new(start_line, end_line));
                    }
                }
            };
            match word {
                "begin" => stack.push((SvBlock::Begin, line)),
                "end" => close_block(&mut stack, SvBlock::Begin, line, &mut folds),
                "module" => stack.push((SvBlock::Module, line)),
                "endmodule" => close_block(&mut stack, SvBlock::Module, line, &mut folds),
                "function" => stack.push((SvBlock::Function, line)),
                "endfunction" => close_block(&mut stack, SvBlock::Function, line, &mut folds),
                "task" => stack.push((SvBlock::Task, line)),
                "endtask" => close_block(&mut stack, SvBlock::Task, line, &mut folds),
                "generate" => stack.push((SvBlock::Generate, line)),
                "endgenerate" => close_block(&mut stack, SvBlock::Generate, line, &mut folds),
                "case" | "casez" | "casex" => stack.push((SvBlock::Case, line)),
                "endcase" => close_block(&mut stack, SvBlock::Case, line, &mut folds),
                _ => {}
            }
            continue;
        }
        index += 1;
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}

pub(super) fn python_fold_ranges(text: &str) -> Vec<FoldRange> {
    let lines: Vec<&str> = text.lines().collect();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut folds = Vec::new();
    let mut last_non_empty_line = 0usize;
    for (line_idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        while let Some(&(open_indent, start_line)) = stack.last() {
            if indent <= open_indent {
                stack.pop();
                if last_non_empty_line.saturating_sub(start_line) >= 2 {
                    folds.push(FoldRange::new(start_line, last_non_empty_line));
                }
            } else {
                break;
            }
        }
        let code_part = trimmed.split('#').next().unwrap_or_default().trim_end();
        if code_part.ends_with(':') {
            stack.push((indent, line_idx));
        }
        last_non_empty_line = line_idx;
    }
    while let Some((_, start_line)) = stack.pop() {
        if last_non_empty_line.saturating_sub(start_line) >= 2 {
            folds.push(FoldRange::new(start_line, last_non_empty_line));
        }
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}

pub(super) fn tcl_fold_ranges(text: &str) -> Vec<FoldRange> {
    let starts = line_starts(text);
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut stack: Vec<usize> = Vec::new();
    let mut folds = Vec::new();
    while index < bytes.len() {
        match bytes[index] {
            b'#' => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'"' => {
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'\\' {
                        index = (index + 2).min(bytes.len());
                    } else if bytes[index] == b'"' {
                        index += 1;
                        break;
                    } else {
                        index += 1;
                    }
                }
            }
            b'\\' => {
                index = (index + 2).min(bytes.len());
            }
            b'{' => {
                stack.push(line_for_offset(&starts, index));
                index += 1;
            }
            b'}' => {
                if let Some(start_line) = stack.pop() {
                    let end_line = line_for_offset(&starts, index);
                    if end_line.saturating_sub(start_line) >= 2 {
                        folds.push(FoldRange::new(start_line, end_line));
                    }
                }
                index += 1;
            }
            _ => index += 1,
        }
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}
