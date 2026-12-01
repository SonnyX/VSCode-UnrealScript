//! Conservative formatter: re-indents lines by brace depth and strips trailing whitespace.
//! It only ever changes whitespace at the start and end of lines, so the token stream (and the
//! compiled result) stays identical.
//!
//! - a line that starts a statement gets the indentation of its block depth;
//! - a continuation line (the previous code line did not end with `;`, `{`, `}` or a label)
//!   keeps its offset relative to the statement's first line;
//! - `case`/`default` sit one level inside `switch`, their statements one more;
//! - state labels (`Begin:`) sit one level out;
//! - defaultproperties lines are each their own statement; `Begin Object`/`End Object` nest;
//! - block comment interiors, `cpptext`, preprocessor directives and `\`-continued macro lines
//!   move with (or stay like) the code around them.

use crate::lexer::{lex, Tk};

#[derive(Clone, Copy)]
pub struct FormatOptions {
    pub tab_size: usize,
    pub insert_spaces: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        FormatOptions {
            tab_size: 4,
            insert_spaces: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Frame {
    Normal,
    Switch { in_case: bool },
    Defaults,
    State,
    Cpp,
}

/// One edit per changed line: (line index, new text of the whole line without its line break)
pub fn format_lines(src: &str, opt: FormatOptions) -> Vec<(usize, String)> {
    let lx = lex(src);
    // per byte: inside a comment?
    let lines: Vec<(usize, usize)> = {
        let mut v = vec![];
        let mut s = 0;
        for (i, c) in src.char_indices() {
            if c == '\n' {
                v.push((s, i));
                s = i + 1;
            }
        }
        v.push((s, src.len()));
        v
    };
    let width = |ws: &str| -> usize {
        let mut w = 0;
        for c in ws.chars() {
            if c == '\t' {
                w = (w / opt.tab_size + 1) * opt.tab_size;
            } else {
                w += 1;
            }
        }
        w
    };
    let render = |w: usize| -> String {
        if opt.insert_spaces {
            " ".repeat(w)
        } else {
            let mut s = "\t".repeat(w / opt.tab_size);
            s.push_str(&" ".repeat(w % opt.tab_size));
            s
        }
    };
    // shift a continuation line by the statement's delta; when that delta is not a whole tab
    // stop but the line sat on one, round it so tab-aligned continuations stay aligned
    let shift = |old: usize, delta: isize| -> usize {
        let t = opt.tab_size as isize;
        let d = if delta % t != 0 && old % opt.tab_size == 0 {
            ((delta + t / 2).div_euclid(t)) * t
        } else {
            delta
        };
        (old as isize + d).max(0) as usize
    };
    let text = |t: &crate::lexer::Token| &src[t.start as usize..t.end as usize];
    let toks = &lx.tokens;
    let mut ti = 0usize; // first token not before the current line
    let mut ci = 0usize; // comment cursor
    let mut stack: Vec<Frame> = vec![];
    let mut prev_end: Option<String> = None; // last significant token of the previous code line
    let mut stmt_delta: isize = 0; // shift applied to the current statement's first line
    let mut prev_line_backslash = false;
    let mut pending_label = false;
    let mut prev_trailing_col: Option<usize> = None; // visual column of the previous line's trailing comment
    let mut out = vec![];
    for (li, &(ls, le)) in lines.iter().enumerate() {
        let raw = &src[ls..le];
        let line = raw.trim_end_matches('\r');
        let cr = &raw[line.len()..];
        let content = line.trim_start();
        let old_ws = &line[..line.len() - content.len()];
        let trimmed_end = content.trim_end();
        // tokens on this line
        while ti < toks.len() && (toks[ti].start as usize) < ls {
            ti += 1;
        }
        let mut tj = ti;
        while tj < toks.len() && (toks[tj].start as usize) < le && toks[tj].kind != Tk::Eof {
            tj += 1;
        }
        let line_toks = &toks[ti..tj];
        while ci < lx.comments.len() && (lx.comments[ci].end as usize) <= ls {
            ci += 1;
        }
        // inside a block comment that started on an earlier line
        let in_comment = ci < lx.comments.len()
            && (lx.comments[ci].start as usize) < ls
            && (lx.comments[ci].end as usize) > ls;
        let in_cpp = stack.last() == Some(&Frame::Cpp);
        let directive = content.starts_with('`') && {
            let n: String = content[1..]
                .trim_start_matches('{')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            matches!(
                n.as_str(),
                "if" | "else" | "endif" | "define" | "include" | "undefine"
            )
        };
        let mut new_ws: Option<String> = None;
        if content.is_empty() {
            new_ws = Some(String::new());
        } else if in_cpp || prev_line_backslash || directive {
            // leave as is
        } else if in_comment {
            let w = shift(width(old_ws), stmt_delta);
            new_ws = Some(render(w));
        } else {
            let depth = stack.iter().filter(|f| **f != Frame::Cpp).count();
            let first = line_toks.first().map(text).unwrap_or("");
            let first_l = first.to_ascii_lowercase();
            let starts_comment =
                line_toks.first().map(|t| t.start as usize).unwrap_or(le) > ls + old_ws.len();
            let in_defaults = stack.last() == Some(&Frame::Defaults);
            let continuation = !in_defaults
                && match &prev_end {
                    Some(p) => {
                        !matches!(p.as_str(), ";" | "{" | "}" | ":") && first != "{" && first != "}"
                    }
                    None => false,
                };
            // a comment-only line at column 0 (commented-out code) or lined up under the previous
            // line's trailing comment stays where it is
            let keep_comment =
                starts_comment && (old_ws.is_empty() || Some(width(old_ws)) == prev_trailing_col);
            if keep_comment {
                new_ws = Some(old_ws.to_string());
            } else if continuation {
                let w = shift(width(old_ws), stmt_delta);
                new_ws = Some(render(w));
            } else {
                let mut level = depth as isize;
                if first == "}" {
                    level -= 1;
                }
                let is_case = (first_l == "case" || first_l == "default")
                    && line_toks.iter().any(|t| text(t) == ":");
                if let Some(Frame::Switch { in_case: true }) = stack.last() {
                    if !is_case && first != "}" {
                        level += 1;
                    }
                }
                // state label `Name:` alone on the line
                let is_label = stack.last() == Some(&Frame::State)
                    && line_toks.len() == 2
                    && line_toks[0].kind == Tk::Ident
                    && text(&line_toks[1]) == ":"
                    && !is_case;
                if is_label {
                    level -= 1;
                }
                if in_defaults
                    && first_l == "end"
                    && line_toks
                        .get(1)
                        .map(|t| text(t).eq_ignore_ascii_case("object"))
                        .unwrap_or(false)
                {
                    level -= 1;
                }
                let w = (level.max(0) as usize) * opt.tab_size;
                stmt_delta = w as isize - width(old_ws) as isize;
                new_ws = Some(render(w));
                pending_label = is_label;
            }
        }
        let _ = pending_label;
        // update block state from this line's tokens
        if !in_cpp {
            for (k, t) in line_toks.iter().enumerate() {
                match text(t).to_ascii_lowercase().as_str() {
                    "{" => {
                        // what opens: look back over the tokens of this statement
                        let mut kind = Frame::Normal;
                        let mut j = ti + k;
                        let mut steps = 0;
                        while j > 0 && steps < 64 {
                            j -= 1;
                            steps += 1;
                            let w = text(&toks[j]).to_ascii_lowercase();
                            if w == ";" || w == "{" || w == "}" {
                                break;
                            }
                            match w.as_str() {
                                "switch" => kind = Frame::Switch { in_case: false },
                                "defaultproperties" | "structdefaultproperties" => {
                                    kind = Frame::Defaults
                                }
                                "cpptext" | "structcpptext" => kind = Frame::Cpp,
                                "state" => {
                                    if kind == Frame::Normal {
                                        kind = Frame::State
                                    }
                                }
                                "function" | "event" => kind = Frame::Normal,
                                _ => {}
                            }
                        }
                        // a state's functions are Normal frames inside it; labels only at state level
                        stack.push(kind);
                        if kind == Frame::Cpp {
                            break;
                        }
                    }
                    "}" => {
                        stack.pop();
                    }
                    "case" | "default" if k == 0 => {
                        if let Some(Frame::Switch { in_case }) = stack.last_mut() {
                            *in_case = true;
                        }
                    }
                    _ => {}
                }
            }
            // `Begin Object` / `End Object` nest inside defaultproperties
            if stack.last() == Some(&Frame::Defaults)
                && line_toks.len() >= 2
                && text(&line_toks[1]).eq_ignore_ascii_case("object")
            {
                let w0 = text(&line_toks[0]);
                if w0.eq_ignore_ascii_case("begin") {
                    stack.push(Frame::Defaults);
                } else if w0.eq_ignore_ascii_case("end")
                    && stack.len() >= 2
                    && stack[stack.len() - 2] == Frame::Defaults
                {
                    stack.pop();
                }
            }
            if let Some(last) = line_toks.last() {
                let lt = text(last).to_string();
                prev_end = Some(lt);
            }
        } else {
            // inside cpptext: only braces count, to find its end
            let mut depth = 0i32;
            for c in line.chars() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            for _ in 0..depth.max(0) {
                stack.push(Frame::Cpp);
            }
            for _ in 0..(-depth).max(0) {
                if stack.last() == Some(&Frame::Cpp) {
                    stack.pop();
                }
            }
        }
        // a line that is only a comment does not end or continue a statement
        prev_line_backslash = trimmed_end.ends_with('\\')
            && (prev_line_backslash || directive || content.starts_with('`'));
        prev_trailing_col = {
            let mut k = ci;
            let mut col = None;
            while k < lx.comments.len() && (lx.comments[k].start as usize) < le {
                let cs = lx.comments[k].start as usize;
                if cs >= ls
                    && line_toks
                        .first()
                        .map(|t| (t.start as usize) < cs)
                        .unwrap_or(false)
                {
                    let before = &src[ls..cs];
                    let ws_len = before.len() - before.trim_start().len();
                    let lead = new_ws
                        .as_deref()
                        .map(width)
                        .unwrap_or_else(|| width(&before[..ws_len]));
                    // visual width of the code before the comment, after re-indenting
                    let mut w = lead;
                    for c in before[ws_len..].chars() {
                        w = if c == '\t' {
                            (w / opt.tab_size + 1) * opt.tab_size
                        } else {
                            w + 1
                        };
                    }
                    col = Some(w);
                    break;
                }
                k += 1;
            }
            if content.is_empty() {
                None
            } else if starts_comment_line(line_toks, ls, old_ws.len(), le) {
                prev_trailing_col.filter(|c| Some(*c) == Some(width(old_ws)))
            } else {
                col
            }
        };
        let new_line = match &new_ws {
            Some(ws) if !content.is_empty() => format!("{}{}", ws, trimmed_end),
            Some(_) => String::new(),
            None => line.trim_end().to_string(),
        };
        let new_line = if in_comment || in_cpp || prev_line_backslash {
            format!(
                "{}{}",
                &new_line[..new_line.len() - trimmed_end.len()],
                content.trim_end()
            )
        } else {
            new_line
        };
        if new_line != line {
            out.push((li, new_line));
        }
        let _ = cr;
    }
    out
}

fn starts_comment_line(line_toks: &[crate::lexer::Token], ls: usize, ws: usize, le: usize) -> bool {
    line_toks.first().map(|t| t.start as usize).unwrap_or(le) > ls + ws
}

/// whole text formatted (for tests)
pub fn format(src: &str, opt: FormatOptions) -> String {
    let edits: std::collections::HashMap<usize, String> =
        format_lines(src, opt).into_iter().collect();
    let mut out = String::with_capacity(src.len());
    let parts: Vec<&str> = src.split('\n').collect();
    for (i, l) in parts.iter().enumerate() {
        let cr = if l.ends_with('\r') { "\r" } else { "" };
        match edits.get(&i) {
            Some(n) => {
                out.push_str(n);
                out.push_str(cr);
            }
            None => out.push_str(l),
        }
        if i + 1 < parts.len() {
            out.push('\n');
        }
    }
    out
}
