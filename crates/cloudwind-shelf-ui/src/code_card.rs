//! Lightweight language detection and syntax tokenization for Code shelf cards.
//!
//! Zero external dependencies, bounded to the first few lines of a clip so card rendering stays
//! instantaneous and uses negligible memory.

/// Syntax token role mapped to Figma's Code card palette in `theme.slint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum TokenRole {
    Default = 0,
    Keyword = 1,
    Function = 2,
    Type = 3,
    Literal = 4,
    Field = 5,
    Comment = 6,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRun {
    pub text: String,
    pub role: TokenRole,
}

/// Detect a concise human-readable language label for the Code card footer (e.g. `"Rust"`,
/// `"TypeScript"`, `"Python"`, `"JSON"`, `"SQL"`, `"Code"`).
pub fn detect_code_language(text: &str) -> &'static str {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "Code";
    }

    // JSON object / array
    if (trimmed.starts_with('{') && trimmed.ends_with('}') || trimmed.starts_with('[') && trimmed.ends_with(']'))
        && trimmed.contains("\":")
    {
        return "JSON";
    }

    // HTML / XML markup
    let head_lower: String = trimmed.chars().take(120).collect::<String>().to_ascii_lowercase();
    if head_lower.starts_with("<!doctype html")
        || head_lower.starts_with("<html")
        || head_lower.starts_with("<div")
        || head_lower.starts_with("<section")
        || head_lower.starts_with("<main")
        || head_lower.starts_with("<template")
    {
        return "HTML";
    }
    if head_lower.starts_with("<?xml") {
        return "XML";
    }

    // Shell / CLI command
    if trimmed.starts_with("#!/bin/")
        || trimmed.starts_with("#!/usr/bin/env bash")
        || trimmed.starts_with("#!/usr/bin/env sh")
        || trimmed.starts_with("$ ")
        || trimmed.starts_with("git ")
        || trimmed.starts_with("cargo ")
        || trimmed.starts_with("npm ")
        || trimmed.starts_with("npx ")
        || trimmed.starts_with("pnpm ")
        || trimmed.starts_with("yarn ")
        || trimmed.starts_with("docker ")
        || trimmed.starts_with("kubectl ")
        || trimmed.starts_with("curl ")
        || trimmed.starts_with("sudo ")
        || trimmed.starts_with("pip ")
        || trimmed.starts_with("uv ")
    {
        return "Shell";
    }

    // Rust
    if contains_any(
        trimmed,
        &[
            "fn ",
            "pub fn ",
            "pub struct ",
            "pub enum ",
            "impl ",
            "let mut ",
            "&mut ",
            "use std::",
            "use crate::",
            "println!(",
            "#[derive(",
            "match ",
        ],
    ) {
        return "Rust";
    }

    // Python
    if contains_any(
        trimmed,
        &[
            "def ",
            "elif ",
            "import numpy",
            "import pandas",
            "from ",
            "self.",
            "__init__",
            "if __name__ ==",
        ],
    ) && !trimmed.contains("function ")
        && !trimmed.contains("=>")
    {
        if trimmed.contains("def ")
            || trimmed.contains("elif ")
            || trimmed.contains("self.")
            || trimmed.contains("__init__")
            || (trimmed.contains("from ") && trimmed.contains(" import "))
        {
            return "Python";
        }
    }

    // Go
    if contains_any(trimmed, &["package main", "func ", ":= ", "fmt.Print", "go func"]) {
        return "Go";
    }

    // C / C++
    if contains_any(trimmed, &["#include <", "#include \"", "std::", "int main(", "nullptr"]) {
        return if trimmed.contains("std::") || trimmed.contains("nullptr") || trimmed.contains("template<") {
            "C++"
        } else {
            "C"
        };
    }

    // SQL
    let upper: String = trimmed.chars().take(256).collect::<String>().to_ascii_uppercase();
    let has_sql_from = upper.contains(" FROM ")
        || upper.contains("\nFROM ")
        || upper.contains("\r\nFROM ")
        || upper.contains("\tFROM ");
    if (upper.starts_with("SELECT ") && has_sql_from)
        || upper.starts_with("INSERT INTO ")
        || upper.starts_with("CREATE TABLE ")
        || upper.starts_with("UPDATE ")
        || upper.starts_with("DELETE FROM ")
    {
        return "SQL";
    }

    // TypeScript vs JavaScript
    if contains_any(
        trimmed,
        &[
            "interface ",
            "export type ",
            "readonly ",
            ": string",
            ": number",
            ": boolean",
            ": Promise<",
            "Record<",
            "}: ",
            "as const",
        ],
    ) {
        return "TypeScript";
    }
    if contains_any(
        trimmed,
        &[
            "function ",
            "const ",
            "export default ",
            "export function ",
            "console.log(",
            " => {",
            "import {",
            "async function ",
        ],
    ) {
        return "JavaScript";
    }

    // Java / C#
    if contains_any(trimmed, &["public class ", "public static void ", "System.out."]) {
        return "Java";
    }
    if contains_any(trimmed, &["namespace ", "Console.WriteLine", "public async Task"]) {
        return "C#";
    }

    // CSS
    if trimmed.contains('{')
        && trimmed.contains('}')
        && contains_any(
            trimmed,
            &[
                "display:",
                "padding:",
                "margin:",
                "background:",
                "border-radius:",
                "font-size:",
                "@media",
            ],
        )
    {
        return "CSS";
    }

    // TOML
    if trimmed.starts_with('[') && contains_any(trimmed, &["[package]", "[dependencies]", "version = \""]) {
        return "TOML";
    }

    "Code"
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// Tokenize up to `max_lines` of a code snippet into compact styled runs per line.
///
/// Leading empty lines are skipped, common leading indentation is dedented so deeply nested
/// snippets stay legible inside the card width, and adjacent runs of the same role are merged.
/// Approximate monospace character budget for a single wrapped line inside a Shelf Code card.
const CARD_WRAP_COLS: usize = 24;

/// Tokenize up to `max_lines` of code for a Shelf Code card.
///
/// Single-line snippets (e.g. long shell commands, minified JSON, long single-line strings) and
/// Shell commands are soft-wrapped across visual lines while preserving syntax highlighting.
/// Multi-line structured code (functions, structs, indented blocks) is kept unwrapped so
/// indentation stays clean on the narrow card.
pub fn tokenize_code_preview(text: &str, max_lines: usize) -> Vec<Vec<TokenRun>> {
    let non_empty_lines = text.lines().filter(|l| !l.trim().is_empty()).take(2).count();
    let should_wrap = non_empty_lines <= 1 || detect_code_language(text) == "Shell";
    if should_wrap {
        tokenize_code_wrapped(text, max_lines, CARD_WRAP_COLS)
    } else {
        // Cards clip horizontally around ~26–36 monospace chars (Small..Large); capping at 42
        // avoids creating invisible off-screen CodeSpan Text items and Parley shaping runs.
        tokenize_code_with_line_cap(text, max_lines, 42)
    }
}

/// Tokenize up to `max_lines` visual lines of code, soft-wrapping any logical line longer than
/// `wrap_cols` characters while preserving each token's syntax highlighting role.
pub fn tokenize_code_wrapped(
    text: &str,
    max_lines: usize,
    wrap_cols: usize,
) -> Vec<Vec<TokenRun>> {
    if max_lines == 0 {
        return Vec::new();
    }
    let wrap_cols = wrap_cols.max(8);

    let raw_lines: Vec<String> = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .skip_while(|l| l.trim().is_empty())
        .take(max_lines)
        .map(|l| l.replace('\t', "  "))
        .collect();

    if raw_lines.is_empty() {
        return Vec::new();
    }

    let (dedent_first, dedent_rest) = compute_dedent(&raw_lines);
    let mut out = Vec::new();

    for (idx, line) in raw_lines.into_iter().enumerate() {
        if out.len() >= max_lines {
            break;
        }
        let strip = if idx == 0 { dedent_first } else { dedent_rest };
        let dedented = if line.len() >= strip && line.is_char_boundary(strip) {
            &line[strip..]
        } else {
            line.as_str()
        };
        let remaining_lines = max_lines - out.len();
        // Bound tokenization to what can fit in the remaining visual lines so huge minified blobs
        // stay O(max_lines * wrap_cols) in both CPU and RAM.
        let max_chars = remaining_lines.saturating_mul(wrap_cols).saturating_add(wrap_cols);
        let capped = truncate_line(dedented, max_chars);
        let runs = tokenize_line(capped);
        for visual in wrap_token_runs(runs, wrap_cols) {
            if out.len() >= max_lines {
                break;
            }
            out.push(visual);
        }
    }

    out
}

/// Tokenize up to `max_lines` of code with a custom per-line character cap (unwrapped).
pub fn tokenize_code_with_line_cap(
    text: &str,
    max_lines: usize,
    max_line_chars: usize,
) -> Vec<Vec<TokenRun>> {
    if max_lines == 0 {
        return Vec::new();
    }

    let raw_lines: Vec<String> = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .skip_while(|l| l.trim().is_empty())
        .take(max_lines)
        .map(|l| l.replace('\t', "  "))
        .collect();

    if raw_lines.is_empty() {
        return Vec::new();
    }

    let (dedent_first, dedent_rest) = compute_dedent(&raw_lines);

    raw_lines
        .into_iter()
        .enumerate()
        .map(|(idx, line)| {
            let strip = if idx == 0 { dedent_first } else { dedent_rest };
            let dedented = if line.len() >= strip && line.is_char_boundary(strip) {
                &line[strip..]
            } else {
                line.as_str()
            };
            // Cap each line length so ultra-long minified lines never bog down Slint text layout.
            let capped = truncate_line(dedented, max_line_chars);
            tokenize_line(capped)
        })
        .collect()
}

fn compute_dedent(raw_lines: &[String]) -> (usize, usize) {
    let first_indent = raw_lines[0].bytes().take_while(|b| *b == b' ').count();
    let min_rest_indent = raw_lines[1..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|b| *b == b' ').count())
        .min();

    // SQLite's `CARD_COLS` runs `ltrim` on text previews, which strips leading spaces from
    // line 0 while leaving lines 1.. at their original block indentation. Detect that case
    // and restore clean relative indentation for lines 1.. so code stays legible on the card.
    match (first_indent, min_rest_indent) {
        (0, Some(rest)) if rest >= 2 => {
            let has_sibling_at_rest = raw_lines[1..].iter().any(|l| {
                let ind = l.bytes().take_while(|b| *b == b' ').count();
                if ind != rest {
                    return false;
                }
                let t = l.trim_start();
                t.starts_with('}')
                    || t.starts_with(']')
                    || t.starts_with(')')
                    || t.starts_with("</")
                    || t.starts_with("else")
                    || t.starts_with("elif ")
                    || t.starts_with("catch")
                    || t.starts_with("except")
                    || t.starts_with("finally")
            });
            if has_sibling_at_rest {
                (0, rest)
            } else if rest >= 6 {
                (0, rest - 2)
            } else {
                (0, 0)
            }
        }
        (first, Some(rest)) => {
            let m = first.min(rest);
            (m, m)
        }
        (first, None) => (first, first),
    }
}

/// Soft-wrap a single tokenized line into visual lines of at most `max_chars` characters,
/// preferring whitespace or code punctuation boundaries while preserving `TokenRole`.
fn wrap_token_runs(runs: Vec<TokenRun>, max_chars: usize) -> Vec<Vec<TokenRun>> {
    if runs.is_empty() {
        return vec![runs];
    }
    let total_chars: usize = runs.iter().map(|r| r.text.chars().count()).sum();
    if total_chars <= max_chars {
        return vec![runs];
    }

    let mut styled: Vec<(char, TokenRole)> = Vec::with_capacity(total_chars);
    for run in runs {
        for ch in run.text.chars() {
            styled.push((ch, run.role));
        }
    }

    let mut lines = Vec::new();
    let mut start = 0;
    let min_space_offset = (max_chars / 3).max(1);
    let min_sep_offset = (max_chars / 2).max(1);

    while start < styled.len() {
        let remaining = styled.len() - start;
        if remaining <= max_chars {
            lines.push(rebuild_runs(&styled[start..]));
            break;
        }

        let limit = start + max_chars;

        // 1. Prefer breaking on whitespace so flags/words stay intact.
        let mut break_at = None;
        let mut broke_on_space = false;
        for idx in (start + min_space_offset..limit).rev() {
            if styled[idx].0 == ' ' {
                break_at = Some(idx);
                broke_on_space = true;
                break;
            }
        }

        // 2. Otherwise break after a natural code/URL separator (/, &, |, ,, ;, =, :).
        if break_at.is_none() {
            for idx in (start + min_sep_offset..limit).rev() {
                if matches!(styled[idx].0, '/' | '&' | '|' | ',' | ';' | '=' | ':') {
                    break_at = Some(idx + 1);
                    break;
                }
            }
        }

        let end = break_at.unwrap_or(limit);
        let slice_end = if broke_on_space { end } else { end };
        lines.push(rebuild_runs(&styled[start..slice_end]));

        start = if broke_on_space {
            // Skip the single break space at the start of the wrapped continuation line.
            end + 1
        } else {
            end
        };
    }

    lines
}

fn rebuild_runs(styled: &[(char, TokenRole)]) -> Vec<TokenRun> {
    let mut runs: Vec<TokenRun> = Vec::new();
    for &(ch, role) in styled {
        if let Some(last) = runs.last_mut() {
            if last.role == role {
                last.text.push(ch);
                continue;
            }
        }
        let mut text = String::new();
        text.push(ch);
        runs.push(TokenRun { text, role });
    }
    runs
}

fn truncate_line(line: &str, max_chars: usize) -> &str {
    match line.char_indices().nth(max_chars) {
        Some((idx, _)) => &line[..idx],
        None => line,
    }
}

fn push_run(runs: &mut Vec<TokenRun>, text: &str, role: TokenRole) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut() {
        if last.role == role {
            last.text.push_str(text);
            return;
        }
    }
    runs.push(TokenRun {
        text: text.to_owned(),
        role,
    });
}

fn tokenize_line(line: &str) -> Vec<TokenRun> {
    let mut runs = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Line comments: // (ignoring URL schemes like https://), --, or # (when not C preprocessor or Rust attribute)
        if (bytes[i] == b'/'
            && i + 1 < len
            && bytes[i + 1] == b'/'
            && (i == 0 || bytes[i - 1] != b':'))
            || (bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'-' && (i + 2 == len || bytes[i + 2] == b' '))
        {
            push_run(&mut runs, &line[i..], TokenRole::Comment);
            break;
        }
        if bytes[i] == b'#' {
            let rest = &line[i..];
            if !rest.starts_with("#include")
                && !rest.starts_with("#define")
                && !rest.starts_with("#[")
                && !rest.starts_with("#![")
                && !rest.starts_with("#ifdef")
                && !rest.starts_with("#endif")
            {
                push_run(&mut runs, rest, TokenRole::Comment);
                break;
            }
        }

        // Rust `&mut` keyword phrase (matches Figma's exact Rust card!)
        if bytes[i] == b'&' && line[i..].starts_with("&mut") {
            let after = i + 4;
            if after == len || !is_ident_continue(bytes[after]) {
                push_run(&mut runs, "&mut", TokenRole::Keyword);
                i = after;
                continue;
            }
        }

        // Quoted strings: "...", '...', `...`
        if matches!(bytes[i], b'"' | b'\'' | b'`') {
            let quote = bytes[i];
            // Avoid treating Rust lifetimes like `'a` as a string literal.
            if quote == b'\''
                && i + 1 < len
                && is_ident_start(bytes[i + 1])
                && (i + 2 == len || bytes[i + 2] != b'\'')
            {
                let start = i;
                i += 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                push_run(&mut runs, &line[start..i], TokenRole::Type);
                continue;
            }
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                let ch = bytes[i];
                i += 1;
                if ch == quote {
                    break;
                }
            }
            // JSON object keys (`"key":`) get Field coloring so JSON cards read with clear hierarchy.
            let mut look = i;
            while look < len && bytes[look] == b' ' {
                look += 1;
            }
            let role = if quote == b'"' && bytes.get(look).copied() == Some(b':') {
                TokenRole::Field
            } else {
                TokenRole::Literal
            };
            push_run(&mut runs, &line[start..i], role);
            continue;
        }

        // Numeric literals
        if bytes[i].is_ascii_digit()
            && (i == 0 || !is_ident_continue(bytes[i - 1]))
        {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            push_run(&mut runs, &line[start..i], TokenRole::Literal);
            continue;
        }

        // Identifiers / keywords / types / functions / fields / HTML tags
        if is_ident_start(bytes[i]) {
            let start = i;
            let preceded_by_dot = start > 0 && bytes[start - 1] == b'.';
            let preceded_by_tag = (start > 0 && bytes[start - 1] == b'<')
                || (start > 1 && bytes[start - 2] == b'<' && bytes[start - 1] == b'/');
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];
            let next_is_call = bytes.get(i).copied() == Some(b'(')
                || (bytes.get(i).copied() == Some(b'!') && bytes.get(i + 1).copied() == Some(b'('));
            let next_is_colon = bytes.get(i).copied() == Some(b':')
                && bytes.get(i + 1).copied() != Some(b':');

            let role = if is_keyword(word) {
                TokenRole::Keyword
            } else if is_literal_word(word) {
                TokenRole::Literal
            } else if preceded_by_tag {
                TokenRole::Type
            } else if next_is_call {
                TokenRole::Function
            } else if preceded_by_dot || (next_is_colon && bytes.get(i + 1).copied() == Some(b' ')) {
                TokenRole::Field
            } else if is_type_word(word) {
                TokenRole::Type
            } else {
                TokenRole::Default
            };
            push_run(&mut runs, word, role);
            continue;
        }

        // Advance one UTF-8 character as default punctuation/whitespace.
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        push_run(&mut runs, &line[i..i + ch_len], TokenRole::Default);
        i += ch_len;
    }

    runs
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_keyword(w: &str) -> bool {
    matches!(
        w,
        "fn" | "pub"
            | "let"
            | "mut"
            | "if"
            | "else"
            | "elif"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "return"
            | "struct"
            | "enum"
            | "impl"
            | "trait"
            | "use"
            | "mod"
            | "const"
            | "static"
            | "async"
            | "await"
            | "move"
            | "ref"
            | "where"
            | "in"
            | "as"
            | "type"
            | "def"
            | "class"
            | "import"
            | "from"
            | "try"
            | "except"
            | "catch"
            | "finally"
            | "with"
            | "yield"
            | "lambda"
            | "pass"
            | "break"
            | "continue"
            | "function"
            | "var"
            | "export"
            | "default"
            | "interface"
            | "extends"
            | "implements"
            | "new"
            | "this"
            | "super"
            | "self"
            | "Self"
            | "package"
            | "func"
            | "go"
            | "defer"
            | "chan"
            | "select"
            | "case"
            | "switch"
            | "public"
            | "private"
            | "protected"
            | "readonly"
            | "SELECT"
            | "FROM"
            | "WHERE"
            | "JOIN"
            | "LEFT"
            | "RIGHT"
            | "INNER"
            | "ON"
            | "GROUP"
            | "ORDER"
            | "BY"
            | "LIMIT"
            | "INSERT"
            | "INTO"
            | "VALUES"
            | "UPDATE"
            | "SET"
            | "DELETE"
            | "CREATE"
            | "TABLE"
            | "AND"
            | "OR"
            | "NOT"
    )
}

fn is_literal_word(w: &str) -> bool {
    matches!(
        w,
        "true" | "false" | "True" | "False" | "null" | "nil" | "None" | "undefined" | "NaN"
    )
}

fn is_type_word(w: &str) -> bool {
    if matches!(
        w,
        "bool"
            | "char"
            | "str"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
            | "void"
            | "int"
            | "float"
            | "double"
            | "string"
            | "number"
            | "boolean"
            | "any"
            | "unknown"
            | "never"
    ) {
        return true;
    }
    // PascalCase type names (at least 2 chars, starts with uppercase, contains at least one lowercase)
    let mut chars = w.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_languages() {
        assert_eq!(
            detect_code_language("fn protect(c: &mut Clip) {\n    if !c.starred { c.save(); }\n}"),
            "Rust"
        );
        assert_eq!(
            detect_code_language("def fetch_items(self, limit):\n    return self.db.all()"),
            "Python"
        );
        assert_eq!(
            detect_code_language("export type ShelfMode = 'normal' | 'drag';\ninterface Card { id: string }"),
            "TypeScript"
        );
        assert_eq!(
            detect_code_language("SELECT id, title FROM items WHERE favorite = 1"),
            "SQL"
        );
        assert_eq!(detect_code_language("{\"theme\": \"dark\", \"size\": 2}"), "JSON");
    }

    #[test]
    fn tokenizes_rust_snippet_matching_figma_roles() {
        let code = "fn protect(c: &mut Clip) {\n    if !c.starred {\n        c.starred = true;\n        c.save();\n    }\n}";
        let lines = tokenize_code_preview(code, 5);
        assert_eq!(lines.len(), 5);
        assert!(lines[0].iter().any(|r| r.text == "fn" && r.role == TokenRole::Keyword));
        assert!(lines[0].iter().any(|r| r.text == "protect" && r.role == TokenRole::Function));
        assert!(lines[0].iter().any(|r| r.text == "&mut" && r.role == TokenRole::Keyword));
        assert!(lines[0].iter().any(|r| r.text == "Clip" && r.role == TokenRole::Type));
        assert!(lines[1].iter().any(|r| r.text == "starred" && r.role == TokenRole::Field));
        assert!(lines[2].iter().any(|r| r.text == "true" && r.role == TokenRole::Literal));
        assert!(lines[3].iter().any(|r| r.text == "save" && r.role == TokenRole::Function));
    }

    #[test]
    fn card_wraps_single_line_shell_and_json_but_keeps_multiline_code_unwrapped() {
        let shell = "curl -X POST https://api.example.com/v1/items -H \"Authorization: Bearer tok\"";
        let wrapped_shell = tokenize_code_preview(shell, 6);
        assert!(
            wrapped_shell.len() >= 3,
            "long single-line shell command should wrap on card, got {} lines",
            wrapped_shell.len()
        );
        assert!(
            wrapped_shell
                .iter()
                .all(|l| l.iter().map(|r| r.text.chars().count()).sum::<usize>() <= CARD_WRAP_COLS)
        );
        assert!(
            wrapped_shell
                .iter()
                .flatten()
                .any(|r| r.role == TokenRole::Literal && r.text.contains("Authorization")),
            "syntax highlighting should be preserved across wrapped lines"
        );

        let minified_json = r#"{"theme":"dark","layout":"compact","sync":true,"workspace":"slipstream"}"#;
        let wrapped_json = tokenize_code_preview(minified_json, 6);
        assert!(
            wrapped_json.len() >= 3,
            "single-line minified JSON should wrap on card, got {} lines",
            wrapped_json.len()
        );

        // Multi-line structured Rust code must NOT wrap on cards even if a line is > 24 chars.
        let multiline_rust = "fn very_long_function_name_with_many_parameters(alpha: usize, beta: usize) -> usize {\n    alpha + beta\n}";
        let rust_lines = tokenize_code_preview(multiline_rust, 6);
        assert_eq!(
            rust_lines.len(),
            3,
            "multi-line structured code should remain unwrapped on cards"
        );
    }

    #[test]
    fn preview_wraps_multiline_code_and_respects_max_lines() {
        let code = "fn alpha() {\n    let msg = \"a very long string literal that exceeds the preview column budget cleanly\";\n}";
        let lines = tokenize_code_wrapped(code, 50, 40);
        assert!(lines.len() >= 4, "long line in multi-line code should soft-wrap in preview");
        assert!(
            lines
                .iter()
                .all(|l| l.iter().map(|r| r.text.chars().count()).sum::<usize>() <= 40)
        );

        let huge = "x".repeat(10_000);
        let bounded = tokenize_code_wrapped(&huge, 10, 40);
        assert_eq!(bounded.len(), 10, "wrapped output must be bounded to max_lines");
    }
}
