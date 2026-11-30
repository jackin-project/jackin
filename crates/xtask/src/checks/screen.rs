// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use super::Check;
use crate::ci::CiStep;
use crate::lex::{Tok, Token, lex_rust};
use crate::repo::{DependencyKind, FileKind, Member, Repo};
use crate::violation::{Violation, sorted};

pub const ALLOWED_LITERALS: &[&str] = &["JACKIN_NO_MOTION"];

const SCREEN_SOURCE: &str = "crates/jackin-tui/src";
const SCREEN_LIB: &str = "crates/jackin-tui/src/lib.rs";

const SCREEN_CHECK_FILE: &str = "crates/xtask/src/checks/screen.rs";

const TRACING_MACROS: [&str; 10] = [
    "trace",
    "debug",
    "info",
    "warn",
    "error",
    "event",
    "trace_span",
    "debug_span",
    "info_span",
    "span",
];

const ERROR_TRAIT: &str = "Error";

const KEYWORDS_BEFORE_PATH: [&str; 13] = [
    "use", "pub", "impl", "for", "dyn", "as", "where", "mut", "in", "let", "return", "else",
    "const",
];

const KEYWORDS_BEFORE_ARRAY: [&str; 13] = [
    "in", "return", "mut", "else", "break", "let", "const", "ref", "dyn", "impl", "if", "while",
    "match",
];

const NON_PATTERN_KEYWORDS: [&str; 7] = ["for", "struct", "impl", "enum", "trait", "type", "union"];

const SILENCING_ATTRIBUTES: [&str; 2] = ["allow", "expect"];

const DRAWING_LINTS: [&str; 2] = ["disallowed_methods", "disallowed_fields"];

const RATATUI_ALLOWED: [&[&str]; 4] = [
    &["Frame"],
    &["layout", "Rect"],
    &["buffer", "Buffer"],
    &["crossterm", "event"],
];

const BUFFER_RENAME: &str = "C1: renames a ratatui Buffer; jackin-tui names the type as Buffer so the drawing gate can see it";
const ALIAS_WORK_LIMIT: usize = 16_384;
const GENERATED_USE_TOKEN_LIMIT: usize = 1024;

#[derive(Clone, Copy, Debug)]
pub struct ScreenCheck {
    allowed: &'static [&'static str],
    alias_work_limit: usize,
}

impl ScreenCheck {
    #[must_use]
    pub const fn production() -> Self {
        Self::with_allowed(ALLOWED_LITERALS)
    }

    #[must_use]
    pub const fn with_allowed(allowed: &'static [&'static str]) -> Self {
        Self {
            allowed,
            alias_work_limit: ALIAS_WORK_LIMIT,
        }
    }
}

impl Check for ScreenCheck {
    fn step(&self) -> CiStep {
        CiStep::Screen
    }

    fn run(&self, repo: &Repo) -> Vec<Violation> {
        let mut violations = Vec::new();
        let mut used: BTreeSet<&str> = BTreeSet::new();
        let files: Vec<_> = repo
            .files()
            .iter()
            .filter(|file| file.kind() == FileKind::Rust && file.path().starts_with(SCREEN_SOURCE))
            .map(|file| ScreenFile::new(file.path(), file.text()))
            .collect();
        let mut roots = BTreeMap::new();
        for dependency in repo
            .members()
            .iter()
            .filter(|member| member.name() == "jackin-tui")
            .flat_map(Member::dependencies)
            .filter(|dependency| dependency.kind() != DependencyKind::Build)
        {
            let name = dependency.alias().replace('-', "_");
            let root = if matches!(dependency.name(), "ratatui" | "ratatui-core") {
                DependencyRoot::Ratatui
            } else {
                DependencyRoot::Other
            }
            .with_visible_name(&name);
            roots
                .entry(name)
                .and_modify(|value| {
                    if *value != root {
                        *value = DependencyRoot::Mixed;
                    }
                })
                .or_insert(root);
        }
        roots
            .entry("ratatui".to_owned())
            .or_insert(DependencyRoot::InferredRatatui);
        let mut paths = ModulePaths {
            directories: vec![ModuleDirectory {
                path: PathBuf::from(SCREEN_SOURCE),
                ..ModuleDirectory::default()
            }],
            exact: BTreeMap::new(),
        };
        let directories: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(source, file)| paths.include(file.path, source))
            .collect();
        let target_roots = target_root_indices(repo, &files);
        let mut reached = vec![false; files.len()];
        let mut context_hits = BTreeMap::new();
        for root in target_roots {
            let types =
                TypeScopes::collect(&files, roots.clone(), &paths, &directories, Some(root), &[]);
            let selected: Vec<_> = types
                .sources
                .iter()
                .map(|source| source.connected)
                .collect();
            for (seen, included) in reached.iter_mut().zip(&selected) {
                *seen |= *included;
            }
            merge_context_hits(
                &mut context_hits,
                context_violations(&files, &types, &selected, self.alias_work_limit),
            );
        }
        let orphaned: Vec<_> = reached.iter().map(|seen| !seen).collect();
        if orphaned.iter().any(|orphan| *orphan) {
            let types = TypeScopes::collect(&files, roots, &paths, &directories, None, &orphaned);
            merge_context_hits(
                &mut context_hits,
                context_violations(&files, &types, &orphaned, self.alias_work_limit),
            );
        }
        let covered_lints: BTreeSet<_> = context_hits
            .keys()
            .filter_map(|(source, token, _, _, message)| {
                (message == "C1: macro-generated drawing lint level cannot be proven safe")
                    .then_some((*source, *token))
            })
            .collect();
        for (_, (count, violation)) in context_hits {
            violations.extend(std::iter::repeat_n(violation, count));
        }
        for (source, file) in files.iter().enumerate() {
            let path = file.path;
            let tokens = &file.tokens;
            violations.extend(index_violations(path, tokens));
            violations.extend(silencing_violations(path, tokens, source, &covered_lints));
            violations.extend(literal_violations(path, tokens, self.allowed, &mut used));
        }
        for entry in self
            .allowed
            .iter()
            .filter(|entry| !files.is_empty() && !used.contains(**entry))
        {
            violations.push(Violation::at_file(
                self.step(),
                Path::new(SCREEN_CHECK_FILE),
                format!("C2: the ALLOWED_LITERALS entry {entry:?} occurs nowhere in {SCREEN_SOURCE}; remove it"),
            ));
        }
        sorted(violations)
    }
}

fn target_root_indices(repo: &Repo, files: &[ScreenFile<'_>]) -> BTreeSet<usize> {
    let mut roots = BTreeSet::new();
    let mut physical = None;
    for target in repo
        .members()
        .iter()
        .filter(|member| member.name() == "jackin-tui")
        .flat_map(Member::targets)
    {
        if let Some(source) = files.iter().position(|file| file.path == target) {
            roots.insert(source);
            continue;
        }
        let Ok(path) = fs::canonicalize(repo.root().join(target)) else {
            continue;
        };
        let index = physical.get_or_insert_with(|| {
            let mut index = BTreeMap::new();
            for (source, file) in files.iter().enumerate() {
                if let Ok(path) = fs::canonicalize(repo.root().join(file.path)) {
                    index
                        .entry(path)
                        .and_modify(|existing: &mut Option<usize>| *existing = None)
                        .or_insert(Some(source));
                }
            }
            index
        });
        if let Some(Some(source)) = index.get(&path) {
            roots.insert(*source);
        }
    }
    roots
}

struct ScreenOccurrence {
    source: usize,
    token: usize,
    violation: Violation,
}

type ContextHits =
    BTreeMap<(usize, usize, Option<PathBuf>, Option<u32>, String), (usize, Violation)>;

fn merge_context_hits(merged: &mut ContextHits, occurrences: Vec<ScreenOccurrence>) {
    let mut counts = BTreeMap::new();
    for ScreenOccurrence {
        source,
        token,
        violation,
    } in occurrences
    {
        let key = (
            source,
            token,
            violation.path.clone(),
            violation.line,
            violation.message.clone(),
        );
        let count = counts.entry(key.clone()).or_insert(0);
        *count += 1;
        merged
            .entry(key)
            .and_modify(|existing| existing.0 = existing.0.max(*count))
            .or_insert((*count, violation));
    }
}

fn context_violations(
    files: &[ScreenFile<'_>],
    types: &TypeScopes<'_>,
    selected: &[bool],
    work_limit: usize,
) -> Vec<ScreenOccurrence> {
    let mut occurrences = Vec::new();
    for (source, _) in files
        .iter()
        .enumerate()
        .filter(|(source, _)| selected[*source])
    {
        let mut violations = Vec::new();
        violations.extend(import_violations(source, types));
        violations.extend(types.direct_import_violations(source));
        violations.extend(types.renamed_imports(source));
        violations.extend(pattern_violations(source, types, work_limit));
        violations.extend(type_alias_violations(source, types));
        violations.extend(macro_lint_level_violations(source, types));
        violations.extend(include_violations(source, types));
        if let Some(conflicts) = types.module_conflicts.get(&source) {
            violations.extend(conflicts.iter().map(|&token| {
                (
                    token,
                    Violation::at_line(
                        CiStep::Screen,
                        files[source].path,
                        files[source].tokens[token].line,
                        "C1: shared module path has unresolved context coverage",
                    ),
                )
            }));
        }
        if let Some(paths) = types.unresolved_module_paths.get(&source) {
            violations.extend(paths.iter().map(|&token| {
                (
                    token,
                    Violation::at_line(
                        CiStep::Screen,
                        files[source].path,
                        files[source].tokens[token].line,
                        "C1: explicit module path coverage is uncertain",
                    ),
                )
            }));
        }
        if let Some(limits) = types.nested_macro_limits.get(&source) {
            violations.extend(limits.iter().map(|&token| {
                (
                    token,
                    Violation::at_line(
                        CiStep::Screen,
                        files[source].path,
                        files[source].tokens[token].line,
                        "C1: nested standard macro provenance exceeded its work limit",
                    ),
                )
            }));
        }
        if let Some(token) = types.include_tracking_limits[source] {
            violations.push((
                token,
                Violation::at_line(
                    CiStep::Screen,
                    files[source].path,
                    files[source].tokens[token].line,
                    "C1: local macro include coverage exceeded its work limit",
                ),
            ));
        }
        if let Some(token) = types.path_tracking_limits[source] {
            violations.push((
                token,
                Violation::at_line(
                    CiStep::Screen,
                    files[source].path,
                    files[source].tokens[token].line,
                    "C1: local macro path coverage exceeded its work limit",
                ),
            ));
        }
        occurrences.extend(
            violations
                .into_iter()
                .map(|(token, violation)| ScreenOccurrence {
                    source,
                    token,
                    violation,
                }),
        );
    }
    occurrences
}

struct ScreenFile<'a> {
    path: &'a Path,
    tokens: Vec<Token>,
    doc_before: Vec<bool>,
    group_ends: Vec<Option<usize>>,
    header_bodies: Vec<Option<usize>>,
    may_supply_matches: bool,
}

impl<'a> ScreenFile<'a> {
    fn new(path: &'a Path, text: &str) -> Self {
        let lexed = lex_rust(text);
        let mut tokens = lexed.tokens;
        for token in &mut tokens {
            if let Tok::Ident(name) | Tok::RawIdent(name) = &mut token.kind
                && !name.is_ascii()
            {
                *name = name.nfc().collect();
            }
        }
        let mut doc_before = vec![false; tokens.len() + 1];
        for comment in lexed.comments {
            if is_doc_comment(&comment.text) {
                doc_before[comment.tokens_before] = true;
            }
        }
        let group_ends = pattern_group_ends(&tokens);
        let header_bodies = header_body_starts(&tokens, &group_ends);
        let may_supply_matches = file_may_supply_matches(&tokens, &group_ends);
        Self {
            path,
            tokens,
            doc_before,
            group_ends,
            header_bodies,
            may_supply_matches,
        }
    }

    fn macro_invocation_literal(&self, group: &Range<usize>) -> Option<MacroLiteral<'_>> {
        let close = group.end - 1;
        let start = group.start + 1;
        let literal = macro_literal(&self.tokens[start..close])?;
        (!self.doc_before[start..=close].iter().any(|&doc| doc)).then_some(literal)
    }
}

fn is_doc_comment(text: &str) -> bool {
    text.starts_with("//!")
        || text.starts_with("///") && !text.starts_with("////")
        || text.starts_with("/*!")
        || text.starts_with("/**") && !text.starts_with("/***") && text != "/**/"
}

fn closing(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if ['(', '[', '{'].iter().any(|c| token.is_punct(*c)) {
            depth += 1;
        } else if [')', ']', '}'].iter().any(|c| token.is_punct(*c)) {
            depth -= 1;
            if depth == 0 {
                return index;
            }
        }
    }
    tokens.len()
}

fn is_path_separator(tokens: &[Token], index: usize) -> bool {
    tokens.get(index).is_some_and(|t| t.is_punct(':'))
        && tokens.get(index + 1).is_some_and(|t| t.is_punct(':'))
}

struct Impl<'a> {
    trait_name: &'a str,
    target: &'a str,
    body: Range<usize>,
}

fn impl_of(tokens: &[Token], index: usize) -> Option<Impl<'_>> {
    let mut depth = 0usize;
    let mut last_ident: Option<&str> = None;
    let mut trait_name: Option<&str> = None;
    let mut target: Option<&str> = None;
    let mut in_where = false;
    let mut position = index + 1;
    while let Some(token) = tokens.get(position) {
        if token.is_punct('<') {
            depth += 1;
        } else if token.is_punct('>') && !tokens[position - 1].is_punct('-') {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && token.is_punct('{') {
            return Some(Impl {
                trait_name: trait_name?,
                target: target?,
                body: position..closing(tokens, position) + 1,
            });
        } else if depth == 0 && token.is_punct(';') {
            return None;
        } else if depth == 0 && token.is_ident("where") {
            in_where = true;
        } else if depth == 0 && !in_where && token.is_ident("for") {
            trait_name = last_ident;
        } else if depth == 0
            && !in_where
            && let Some(ident) = token.ident()
        {
            last_ident = Some(ident);
            if trait_name.is_some() {
                target = Some(ident);
            }
        }
        position += 1;
    }
    None
}

fn error_types(tokens: &[Token]) -> BTreeSet<&str> {
    (0..tokens.len())
        .filter(|index| tokens[*index].is_ident("impl"))
        .filter_map(|index| impl_of(tokens, index))
        .filter(|found| found.trait_name == ERROR_TRAIT)
        .map(|found| found.target)
        .collect()
}

fn cfg_test_module(tokens: &[Token], index: usize) -> Option<Range<usize>> {
    cfg_test_bounds(tokens, index, |open| closing(tokens, open) + 1)
}

fn cfg_test_bounds(
    tokens: &[Token],
    index: usize,
    group_end: impl Fn(usize) -> usize,
) -> Option<Range<usize>> {
    let attribute = [
        |t: &Token| t.is_punct('#'),
        |t: &Token| t.is_punct('['),
        |t: &Token| t.is_ident("cfg"),
        |t: &Token| t.is_punct('('),
        |t: &Token| t.is_ident("test"),
        |t: &Token| t.is_punct(')'),
        |t: &Token| t.is_punct(']'),
    ];
    for (offset, matches) in attribute.iter().enumerate() {
        if !tokens.get(index + offset).is_some_and(matches) {
            return None;
        }
    }
    let mut position = index + attribute.len();
    if tokens.get(position).is_some_and(|t| t.is_ident("pub")) {
        position += 1;
        if tokens.get(position).is_some_and(|t| t.is_punct('(')) {
            position = group_end(position);
        }
    }
    if !tokens.get(position)?.is_ident("mod") || tokens.get(position + 1)?.ident().is_none() {
        return None;
    }
    let open = position + 2;
    tokens
        .get(open)?
        .is_punct('{')
        .then(|| open..group_end(open))
}

fn macro_arguments(tokens: &[Token], index: usize) -> Option<Range<usize>> {
    let name = tokens[index].ident()?;
    if !TRACING_MACROS.contains(&name) || !tokens.get(index + 1)?.is_punct('!') {
        return None;
    }
    let open = index + 2;
    let opens = ['(', '[', '{']
        .iter()
        .any(|c| tokens.get(open).is_some_and(|t| t.is_punct(*c)));
    opens.then(|| open..closing(tokens, open) + 1)
}

fn error_attribute(tokens: &[Token], index: usize) -> Option<Range<usize>> {
    let is_error = tokens[index].is_punct('#')
        && tokens.get(index + 1)?.is_punct('[')
        && tokens.get(index + 2)?.is_ident("error")
        && tokens.get(index + 3)?.is_punct('(');
    is_error.then(|| index + 1..closing(tokens, index + 1) + 1)
}

fn allowed_ranges(tokens: &[Token]) -> Vec<Range<usize>> {
    let errors = error_types(tokens);
    let mut ranges = Vec::new();
    for index in 0..tokens.len() {
        if tokens[index].is_ident("impl")
            && let Some(found) = impl_of(tokens, index)
            && (found.trait_name == "Debug"
                || (found.trait_name == "Display" && errors.contains(found.target)))
        {
            ranges.push(found.body);
        }
        ranges.extend(cfg_test_module(tokens, index));
        ranges.extend(macro_arguments(tokens, index));
        ranges.extend(error_attribute(tokens, index));
    }
    ranges
}

fn literal_violations<'a>(
    path: &Path,
    tokens: &[Token],
    allowed: &[&'a str],
    used: &mut BTreeSet<&'a str>,
) -> Vec<Violation> {
    let ranges = allowed_ranges(tokens);
    let mut violations = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let Some(text) = token.string() else {
            continue;
        };
        if ranges.iter().any(|range| range.contains(&index)) {
            continue;
        }
        if allowed.contains(&text) {
            if let Some(entry) = allowed.iter().find(|entry| **entry == text) {
                used.insert(*entry);
            }
            continue;
        }
        violations.push(Violation::at_line(
            CiStep::Screen,
            path,
            token.line,
            format!(
                "C2: the string literal \"{text}\" is outside a Debug impl, a Display impl of an error type, a tracing macro, an error attribute, a test module and ALLOWED_LITERALS; screen text comes from the baseline or from a domain crate"
            ),
        ));
    }
    violations
}

#[derive(Clone)]
struct PathLeaf<'a> {
    segments: Vec<&'a str>,
    rename: Option<(&'a str, u32)>,
    root: usize,
    terminal: usize,
    absolute: bool,
}

fn path_tree<'a>(
    tokens: &'a [Token],
    position: &mut usize,
    prefix: &[&'a str],
    inherited_root: Option<usize>,
    inherited_absolute: bool,
    out: &mut Vec<PathLeaf<'a>>,
) {
    path_tree_inner(
        tokens,
        position,
        prefix,
        inherited_root,
        inherited_absolute,
        false,
        out,
    );
}

fn path_tree_inner<'a>(
    tokens: &'a [Token],
    position: &mut usize,
    prefix: &[&'a str],
    inherited_root: Option<usize>,
    inherited_absolute: bool,
    macro_roots: bool,
    out: &mut Vec<PathLeaf<'a>>,
) {
    let mut path = prefix.to_vec();
    let mut root = inherited_root;
    let mut absolute = inherited_absolute;
    if is_path_separator(tokens, *position) {
        *position += 2;
        path.clear();
        root = None;
        absolute = true;
    }
    let mut rename = None;
    let mut terminal = None;
    while let Some(token) = tokens.get(*position) {
        if token.is_punct('{') {
            *position += 1;
            loop {
                path_tree_inner(tokens, position, &path, root, absolute, macro_roots, out);
                match tokens.get(*position) {
                    Some(next) if next.is_punct(',') => *position += 1,
                    Some(next) if next.is_punct('}') => {
                        *position += 1;
                        return;
                    }
                    _ => return,
                }
            }
        }
        let segment = if token.is_punct('*') {
            "*"
        } else if let Some(ident) = token.ident() {
            ident
        } else if macro_roots
            && path.is_empty()
            && !absolute
            && token.is_punct('$')
            && tokens
                .get(*position + 1)
                .is_some_and(|next| next.is_keyword("crate"))
        {
            *position += 1;
            "crate"
        } else {
            break;
        };
        root.get_or_insert(*position);
        terminal = Some(*position);
        path.push(segment);
        *position += 1;
        if segment != "*" && is_path_separator(tokens, *position) {
            *position += 2;
            continue;
        }
        if tokens.get(*position).is_some_and(|t| t.is_ident("as")) {
            rename = tokens
                .get(*position + 1)
                .and_then(Token::ident)
                .map(|name| (name, token.line));
            *position += 2;
        }
        break;
    }
    if path.len() > prefix.len() || prefix.is_empty() {
        out.push(PathLeaf {
            segments: path,
            rename,
            root: root.unwrap_or(*position),
            terminal: terminal.unwrap_or(*position),
            absolute,
        });
    }
}

fn reached_path_states(source: usize, types: &TypeScopes<'_>) -> BTreeMap<usize, u8> {
    let file = &types.files[source];
    let tokens = &file.tokens;
    let mut reached = BTreeMap::new();
    for &(index, _, scope, _) in &types.reached_paths[source] {
        let Some(name) = tokens[index].ident() else {
            continue;
        };
        let state = reached.entry(index).or_insert(0u8);
        if *state == 5 {
            continue;
        }
        let mut work = AliasWork::Limited(4096);
        let conditional = types.conditional_root_in_scope(scope, name, false);
        let visible = types.external_root_visible(scope, name, false, &mut work);
        let candidate = if matches!(visible, Err(AliasResolutionError::WorkLimit)) {
            3
        } else if conditional {
            2
        } else if matches!(
            visible,
            Err(AliasResolutionError::UncertainGlobRoot
                | AliasResolutionError::UncertainGeneratedExternRoot)
        ) {
            1
        } else if matches!(visible, Err(AliasResolutionError::AmbiguousCargoRoot)) {
            4
        } else if visible.is_err() {
            2
        } else if matches!(visible, Ok(true)) {
            5
        } else {
            0
        };
        *state = (*state).max(candidate);
    }
    reached
}

fn uncertain_root_violation(
    source: usize,
    index: usize,
    error: AliasResolutionError,
    types: &TypeScopes<'_>,
    reached: &mut BTreeMap<usize, u8>,
) -> Option<(usize, Violation)> {
    if !matches!(error, AliasResolutionError::UncertainExportRoot) {
        types
            .proven_field_pattern_scope(source, index, &mut AliasWork::Unlimited)
            .ok()
            .flatten()?;
        if let Some(state) = reached.get_mut(&index) {
            let cargo = matches!(error, AliasResolutionError::AmbiguousCargoRoot);
            *state = (*state).max(if cargo { 4 } else { 1 });
            return None;
        }
    }
    let file = &types.files[source];
    let mut position = index;
    let mut paths = Vec::new();
    path_tree(&file.tokens, &mut position, &[], None, false, &mut paths);
    if paths.iter().all(|leaf| {
        RATATUI_ALLOWED
            .iter()
            .any(|prefix| leaf.segments[1..].starts_with(prefix))
    }) {
        return None;
    }
    let message = match error {
        AliasResolutionError::AmbiguousCargoRoot => {
            "C1: target-dependent Cargo alias leaves ratatui root provenance uncertain"
        }
        AliasResolutionError::UncertainExportRoot => {
            "C1: exported macro invocation leaves ratatui root provenance uncertain"
        }
        _ => "C1: wildcard import leaves ratatui root provenance uncertain",
    };
    Some((
        index,
        Violation::at_line(CiStep::Screen, file.path, file.tokens[index].line, message),
    ))
}

fn import_violations(source: usize, types: &TypeScopes<'_>) -> Vec<(usize, Violation)> {
    let file = &types.files[source];
    let path = file.path;
    let tokens = &file.tokens;
    let mut violations = Vec::new();
    let mut reached = reached_path_states(source, types);
    let exported = types.exported_path_sites(source);
    for (index, token) in tokens.iter().enumerate() {
        if reached.get(&index) == Some(&5)
            || types.sources[source].use_enclosing[index].is_some()
            || !is_path_separator(tokens, index + 1)
        {
            continue;
        }
        let continues_path = index >= 3
            && is_path_separator(tokens, index - 2)
            && tokens[index - 3].ident().is_some()
            && !KEYWORDS_BEFORE_PATH
                .iter()
                .any(|keyword| tokens[index - 3].is_keyword(keyword));
        if !continues_path
            && token
                .ident()
                .is_some_and(|name| types.conditional_root_at(source, index, name))
        {
            if let Some(state) = reached.get_mut(&index) {
                *state = (*state).max(2);
                continue;
            }
            let mut position = index;
            let mut paths = Vec::new();
            path_tree(tokens, &mut position, &[], None, false, &mut paths);
            if paths.iter().any(|leaf| {
                !RATATUI_ALLOWED
                    .iter()
                    .any(|prefix| leaf.segments[1..].starts_with(prefix))
            }) {
                violations.push((
                    index,
                    Violation::at_line(
                        CiStep::Screen,
                        path,
                        token.line,
                        "C1: conditional declaration leaves ratatui root provenance uncertain",
                    ),
                ));
            }
            continue;
        }
        let root = token.ident().map(|name| {
            let visible = types.root_at(source, index, name);
            if !matches!(visible, Ok(true)) && exported.contains(&index) {
                Err(AliasResolutionError::UncertainExportRoot)
            } else {
                visible
            }
        });
        if !continues_path
            && let Some(Err(
                error @ (AliasResolutionError::UncertainGlobRoot
                | AliasResolutionError::UncertainGeneratedExternRoot
                | AliasResolutionError::AmbiguousCargoRoot
                | AliasResolutionError::UncertainExportRoot),
            )) = root
        {
            violations.extend(uncertain_root_violation(
                source,
                index,
                error,
                types,
                &mut reached,
            ));
            continue;
        }
        let starts_path = matches!(root, Some(Ok(true))) && !continues_path;
        if !starts_path {
            continue;
        }
        if let Some(state) = reached.get_mut(&index) {
            *state = 5;
            continue;
        }
        let mut position = index;
        let mut paths = Vec::new();
        path_tree(tokens, &mut position, &[], None, false, &mut paths);
        for leaf in paths {
            let rest = &leaf.segments[1..];
            let allowed = RATATUI_ALLOWED
                .iter()
                .any(|prefix| rest.starts_with(prefix));
            if !allowed {
                violations.push((leaf.terminal, Violation::at_line(
                    CiStep::Screen,
                    path,
                    token.line,
                    format!(
                        "C1: imports {}; jackin-tui may import only Frame, Rect, Buffer and crossterm::event from ratatui",
                        leaf.segments.join("::")
                    ),
                )));
            }
        }
    }
    for (index, state) in reached {
        if state == 0 {
            continue;
        }
        let mut position = index;
        let mut paths = Vec::new();
        path_tree(tokens, &mut position, &[], None, false, &mut paths);
        for leaf in paths {
            if RATATUI_ALLOWED
                .iter()
                .any(|prefix| leaf.segments[1..].starts_with(prefix))
            {
                continue;
            }
            let message = if state == 1 {
                "C1: wildcard import leaves ratatui root provenance uncertain".to_owned()
            } else if state == 2 {
                "C1: conditional declaration leaves ratatui root provenance uncertain".to_owned()
            } else if state == 3 {
                "C1: Screen alias resolution exceeded its work limit for this path".to_owned()
            } else if state == 4 {
                "C1: target-dependent Cargo alias leaves ratatui root provenance uncertain"
                    .to_owned()
            } else {
                format!(
                    "C1: imports {}; jackin-tui may import only Frame, Rect, Buffer and crossterm::event from ratatui",
                    leaf.segments.join("::")
                )
            };
            violations.push((
                leaf.terminal,
                Violation::at_line(CiStep::Screen, path, tokens[index].line, message),
            ));
        }
    }
    violations
}

fn test_modules(tokens: &[Token]) -> Vec<Range<usize>> {
    (0..tokens.len())
        .filter_map(|index| cfg_test_module(tokens, index))
        .collect()
}

fn is_index_open(tokens: &[Token], index: usize) -> bool {
    if !tokens[index].is_punct('[') || index == 0 {
        return false;
    }
    let before = &tokens[index - 1];
    before.is_punct(')')
        || before.is_punct(']')
        || before.is_punct('?')
        || before
            .ident()
            .is_some_and(|ident| !KEYWORDS_BEFORE_ARRAY.contains(&ident))
}

fn is_range_index(tokens: &[Token], open: usize) -> bool {
    let close = closing(tokens, open).min(tokens.len());
    let mut depth = 0usize;
    for index in open + 1..close {
        let token = &tokens[index];
        if ['(', '[', '{'].iter().any(|c| token.is_punct(*c)) {
            depth += 1;
        } else if [')', ']', '}'].iter().any(|c| token.is_punct(*c)) {
            depth = depth.saturating_sub(1);
        } else if depth == 0
            && token.is_punct('.')
            && tokens.get(index + 1).is_some_and(|next| next.is_punct('.'))
        {
            return true;
        }
    }
    false
}

fn index_violations(path: &Path, tokens: &[Token]) -> Vec<Violation> {
    let tests = test_modules(tokens);
    (0..tokens.len())
        .filter(|index| is_index_open(tokens, *index) && !is_range_index(tokens, *index))
        .filter(|index| !tests.iter().any(|range| range.contains(index)))
        .map(|index| {
            Violation::at_line(
                CiStep::Screen,
                path,
                tokens[index].line,
                "C1: indexes with [..]; indexing a ratatui Buffer draws a cell, and jackin-tui draws nothing",
            )
        })
        .collect()
}

fn type_alias_violations(source: usize, types: &TypeScopes<'_>) -> Vec<(usize, Violation)> {
    let file = &types.files[source];
    let tokens = &file.tokens;
    tokens
        .iter()
        .enumerate()
        .filter(|(_, token)| token.is_ident("type"))
        .filter_map(|(index, token)| {
            let alias = TypeAlias::parse(tokens, index, source)?;
            let message = alias_type_positions(source, types, alias.value.clone()).find_map(|target| {
                let message = match types.may_be_ratatui_buffer(
                    source,
                    target,
                    BufferReference::Rename,
                    &mut AliasWork::Unlimited,
                ) {
                    Ok(true) if types.nominal_rename(source, target, &alias) => return None,
                    Ok(true) => BUFFER_RENAME,
                    Err(AliasResolutionError::ConditionalRoot) => {
                        "C1: conditional declaration leaves ratatui root provenance uncertain"
                    }
                    Err(
                        AliasResolutionError::UncertainGlobRoot
                        | AliasResolutionError::UncertainGeneratedExternRoot,
                    ) => "C1: wildcard import leaves ratatui root provenance uncertain",
                    Err(AliasResolutionError::AmbiguousCargoRoot) => {
                        "C1: target-dependent Cargo alias leaves ratatui root provenance uncertain"
                    }
                    _ => return None,
                };
                if associated_argument_name(tokens, target)
                    || tokens[target].ident().is_some_and(|name| {
                        !is_path_separator(tokens, target.wrapping_sub(2))
                            && alias.type_parameter_slot(tokens, name).is_some()
                    })
                {
                    return None;
                }
                Some(message)
            })?;
            Some((
                index,
                Violation::at_line(CiStep::Screen, file.path, token.line, message),
            ))
        })
        .collect()
}

fn alias_type_positions<'a>(
    source: usize,
    types: &'a TypeScopes<'_>,
    value: Range<usize>,
) -> impl Iterator<Item = usize> + 'a {
    let file = &types.files[source];
    let tokens = &file.tokens;
    let mut pending = vec![value];
    let mut opaque_end = 0;
    std::iter::from_fn(move || {
        loop {
            let range = pending.last_mut()?;
            if range.is_empty() {
                pending.pop();
                continue;
            }
            let index = range.start;
            range.start += 1;
            if index < opaque_end {
                return Some(index);
            }
            let token = &tokens[index];
            if let Some(open) = opaque_group_open(tokens, index)
                && let Some(end) = file.group_ends[open].filter(|&end| end <= range.end)
            {
                if token.is_punct('#') || types.alias_macro_input_is_inert(source, index, range.end)
                {
                    range.start = end;
                    continue;
                }
                opaque_end = end;
            }
            if let Some(end) = file.group_ends[index].filter(|&end| end <= range.end) {
                if token.is_punct('{') {
                    range.start = end;
                    continue;
                }
                if token.is_punct('[') {
                    let mut boundary = index + 1;
                    while boundary < end - 1 && !tokens[boundary].is_punct(';') {
                        boundary = file.group_ends[boundary]
                            .unwrap_or(boundary + 1)
                            .min(end - 1);
                    }
                    range.start = end;
                    pending.push(index + 1..boundary);
                    continue;
                }
            }
            return Some(index);
        }
    })
}

fn generic_slots(tokens: &[Token], open: usize) -> Option<(Vec<Range<usize>>, usize)> {
    if !tokens.get(open)?.is_punct('<') {
        return None;
    }
    let mut slots = Vec::new();
    let mut start = open + 1;
    let mut index = start;
    let mut depth = 0;
    while let Some(token) = tokens.get(index) {
        if ['(', '[', '{'].iter().any(|c| token.is_punct(*c)) {
            index = closing(tokens, index) + 1;
            continue;
        }
        if token.is_punct('<') {
            depth += 1;
        } else if token.is_punct('>') && !tokens[index - 1].is_punct('-') {
            if depth == 0 {
                if start < index {
                    slots.push(start..index);
                }
                return Some((slots, index + 1));
            }
            depth -= 1;
        } else if token.is_punct(',') && depth == 0 {
            slots.push(start..index);
            start = index + 1;
        }
        index += 1;
    }
    None
}

fn pattern_group_ends(tokens: &[Token]) -> Vec<Option<usize>> {
    let mut ends = vec![None; tokens.len()];
    let mut opens = Vec::new();
    let mut groups = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token.kind {
            Tok::Punct('(' | '[' | '{') => groups.push((index, opens.len())),
            Tok::Punct(')' | ']' | '}') => {
                if let Some((open, start)) = groups.pop() {
                    ends[open] = Some(index + 1);
                    opens.truncate(start);
                }
            }
            Tok::Punct('<') => opens.push(index),
            Tok::Punct('>')
                if opens.len() > groups.last().map_or(0, |&(_, start)| start)
                    && !tokens[index - 1].is_punct('-') =>
            {
                if let Some(open) = opens.pop() {
                    ends[open] = Some(index + 1);
                }
            }
            _ => {}
        }
    }
    ends
}

fn associated_argument_name(tokens: &[Token], index: usize) -> bool {
    if !tokens
        .get(index.wrapping_sub(1))
        .is_some_and(|token| matches!(token.kind, Tok::Punct('<' | ',')))
    {
        return false;
    }
    let after_name = index + 1;
    let arguments = after_name + 2 * usize::from(is_path_separator(tokens, after_name));
    let boundary = if tokens
        .get(arguments)
        .is_some_and(|token| token.is_punct('<'))
    {
        let Some((_, end)) = generic_slots(tokens, arguments) else {
            return false;
        };
        end
    } else {
        after_name
    };
    tokens.get(boundary).is_some_and(|token| {
        token.is_punct('=')
            || token.is_punct(':')
                && (!is_path_separator(tokens, boundary) || is_path_separator(tokens, boundary + 1))
    })
}

fn alias_boundary(tokens: &[Token], mut index: usize) -> Option<usize> {
    let mut depth = 0usize;
    while let Some(token) = tokens.get(index) {
        match &token.kind {
            Tok::Punct('(' | '[' | '{') => index = closing(tokens, index),
            Tok::Punct('<') => depth += 1,
            Tok::Punct('>') if !tokens[index - 1].is_punct('-') => depth = depth.checked_sub(1)?,
            Tok::Punct('=') if depth == 0 => return Some(index),
            Tok::Ident(name) if depth == 0 && name == "where" => return Some(index),
            Tok::Punct(';') => return (depth == 0).then_some(index),
            Tok::Punct(')' | ']' | '}') => return None,
            _ => {}
        }
        index += 1;
    }
    None
}

struct TypeAlias {
    source: usize,
    declaration: usize,
    parameters: Vec<Range<usize>>,
    conditional: Vec<bool>,
    opaque: Vec<bool>,
    has_conditional: bool,
    declaration_uncertain: bool,
    value: Range<usize>,
}

fn parameter_attributes(
    tokens: &[Token],
    mut range: Range<usize>,
) -> Option<(Range<usize>, bool, bool)> {
    let mut conditional = false;
    let mut opaque = false;
    while range.start < range.end && tokens[range.start].is_punct('#') {
        let open = range.start + 1;
        if !tokens.get(open).is_some_and(|token| token.is_punct('[')) {
            return None;
        }
        let close = closing(&tokens[..range.end], open);
        if close >= range.end {
            return None;
        }
        let attribute = &tokens[open + 1..close];
        let constant = |name: &str| {
            matches!(attribute, [cfg, outer, inner, args, args_end, outer_end]
            if cfg.is_keyword("cfg") && outer.is_punct('(') && inner.is_ident(name)
                && args.is_punct('(') && args_end.is_punct(')') && outer_end.is_punct(')'))
        };
        if constant("any") {
            return None;
        }
        if !constant("all") && !inert_lint_attribute(attribute) {
            conditional = true;
            opaque |= !attribute
                .first()
                .is_some_and(|token| token.is_keyword("cfg"));
        }
        range.start = close + 1;
    }
    (!range.is_empty()).then_some((range, conditional, opaque))
}

impl TypeAlias {
    fn parse(tokens: &[Token], index: usize, source: usize) -> Option<Self> {
        tokens.get(index + 1)?.ident()?;
        let after_name = index + 2;
        let (parameters, mut assignment) = if tokens.get(after_name)?.is_punct('<') {
            generic_slots(tokens, after_name)?
        } else {
            (Vec::new(), after_name)
        };
        if tokens.get(assignment)?.is_ident("where") {
            assignment = alias_boundary(tokens, assignment + 1)?;
        }
        if !tokens[assignment].is_punct('=') {
            return None;
        }
        let start = assignment + 1;
        let end = alias_boundary(tokens, start)?;
        let terminator = if tokens[end].is_ident("where") {
            alias_boundary(tokens, end + 1)?
        } else {
            end
        };
        let mut normalized = Vec::new();
        let mut conditional = Vec::new();
        let mut opaque = Vec::new();
        for (range, presence, transform) in parameters
            .into_iter()
            .filter_map(|range| parameter_attributes(tokens, range))
        {
            normalized.push(range);
            conditional.push(presence);
            opaque.push(transform);
        }
        let has_conditional = conditional.iter().any(|value| *value);
        (start < end && tokens[terminator].is_punct(';')).then_some(Self {
            source,
            declaration: index,
            parameters: normalized,
            conditional,
            opaque,
            has_conditional,
            declaration_uncertain: uncertain_type_binding(tokens, index),
            value: start..end,
        })
    }

    fn type_parameter_slot(&self, tokens: &[Token], name: &str) -> Option<usize> {
        self.parameters.iter().position(|range| {
            !range.is_empty()
                && !tokens[range.start].is_ident("const")
                && tokens[range.start].is_ident(name)
        })
    }

    fn type_parameter_default(&self, tokens: &[Token], slot: usize) -> Option<Range<usize>> {
        let parameters = self.parameters.get(..=slot)?;
        if parameters.iter().any(|range| {
            range.is_empty()
                || !(tokens[range.start].ident().is_some()
                    || tokens[range.start].kind == Tok::Lifetime)
        }) {
            return None;
        }
        let parameter = parameters.last()?;
        let equals = alias_boundary(&tokens[..parameter.end], parameter.start + 1)?;
        let start = equals + 1;
        (tokens[equals].is_punct('=') && start < parameter.end).then_some(start..parameter.end)
    }
}

struct AliasApplication<'a> {
    alias: &'a TypeAlias,
    arguments: Vec<Range<usize>>,
    argument_source: usize,
    elided_lifetimes: usize,
    conditional_lifetimes: bool,
    available: usize,
}

struct TypeSpan {
    source: usize,
    range: Range<usize>,
}

impl<'a> AliasApplication<'a> {
    fn new(
        files: &[ScreenFile<'_>],
        alias: &'a TypeAlias,
        argument_source: usize,
        arguments: Vec<Range<usize>>,
        work: &mut AliasWork,
    ) -> Result<Option<Self>, AliasResolutionError> {
        let declared =
            count_leading_lifetimes(&files[alias.source].tokens, &alias.parameters, work)?;
        let conditional_lifetimes = alias.conditional[..declared].iter().any(|value| *value);
        let supplied = count_leading_lifetimes(&files[argument_source].tokens, &arguments, work)?;
        if !conditional_lifetimes && supplied != 0 && supplied != declared {
            return Ok(None);
        }
        Ok(Some(Self {
            alias,
            arguments,
            argument_source,
            elided_lifetimes: declared.saturating_sub(supplied),
            conditional_lifetimes,
            available: alias.parameters.len(),
        }))
    }
}

fn count_leading_lifetimes(
    tokens: &[Token],
    slots: &[Range<usize>],
    work: &mut AliasWork,
) -> Result<usize, AliasResolutionError> {
    for (index, slot) in slots.iter().enumerate() {
        work.charge(1)?;
        if slot.is_empty() || tokens[slot.start].kind != Tok::Lifetime {
            return Ok(index);
        }
    }
    Ok(slots.len())
}

enum AliasWork {
    Limited(usize),
    BoundedNoFiles(usize),
    Unlimited,
}

#[derive(Clone, Copy)]
enum AliasResolutionError {
    WorkLimit,
    ConditionalParameters,
    ConditionalRoot,
    UncertainGlobRoot,
    UncertainGeneratedExternRoot,
    UncertainExportRoot,
    AmbiguousCargoRoot,
    ConditionalMacro,
}

fn glob_shadow(generated_extern: bool) -> Result<bool, AliasResolutionError> {
    if generated_extern {
        Err(AliasResolutionError::UncertainGeneratedExternRoot)
    } else {
        Ok(false)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DependencyRoot {
    Ratatui,
    CanonicalAlias,
    InferredRatatui,
    Other,
    Mixed,
}

#[derive(Clone, Copy)]
enum RootEvidence {
    AllowInferred,
    ManifestOnly,
}

impl DependencyRoot {
    fn with_visible_name(self, name: &str) -> Self {
        if self == Self::Other && name == "ratatui" {
            Self::CanonicalAlias
        } else {
            self
        }
    }

    fn may_be_ratatui(self) -> bool {
        self != Self::Other
    }

    fn resolution(self) -> Result<bool, AliasResolutionError> {
        match self {
            Self::Ratatui | Self::CanonicalAlias | Self::InferredRatatui => Ok(true),
            Self::Other => Ok(false),
            Self::Mixed => Err(AliasResolutionError::AmbiguousCargoRoot),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AliasProvenance {
    RatatuiBuffer,
    NonRatatuiNominal,
    Unknown,
}

fn nominal_alias_path(tokens: &[Token], end: usize, span: &Range<usize>) -> AliasProvenance {
    let arguments = end + 1 + 2 * usize::from(is_path_separator(tokens, end + 1));
    if end + 1 == span.end
        || generic_slots(&tokens[..span.end], arguments)
            .is_some_and(|(_, boundary)| boundary == span.end)
    {
        AliasProvenance::NonRatatuiNominal
    } else {
        AliasProvenance::Unknown
    }
}

fn alias_path_arguments(
    tokens: &[Token],
    end: usize,
    span: &Range<usize>,
) -> Option<Vec<Range<usize>>> {
    if end + 1 == span.end {
        return Some(Vec::new());
    }
    let arguments = end + 1 + 2 * usize::from(is_path_separator(tokens, end + 1));
    let (slots, boundary) = generic_slots(&tokens[..span.end], arguments)?;
    (boundary == span.end).then_some(slots)
}

fn stable_alias_provenance(value: AliasProvenance, uncertain: bool) -> AliasProvenance {
    if uncertain && value == AliasProvenance::NonRatatuiNominal {
        AliasProvenance::Unknown
    } else {
        value
    }
}

impl AliasWork {
    fn permits_file_modules(&self) -> bool {
        matches!(self, Self::Limited(_))
    }

    fn charge(&mut self, units: usize) -> Result<(), AliasResolutionError> {
        if let Self::Limited(remaining) | Self::BoundedNoFiles(remaining) = self {
            *remaining = remaining
                .checked_sub(units)
                .ok_or(AliasResolutionError::WorkLimit)?;
        }
        Ok(())
    }

    fn charge_name(&mut self, name: &str) -> Result<(), AliasResolutionError> {
        self.charge(name.len().saturating_add(1))
    }
}

struct EnumVariants<'a> {
    named: BTreeSet<&'a str>,
    occupied: BTreeSet<&'a str>,
    complete: bool,
}

fn enum_named_variants<'a>(
    file: &'a ScreenFile<'_>,
    declaration: usize,
) -> Option<EnumVariants<'a>> {
    let tokens = &file.tokens;
    let body = enum_body_after_name(tokens, &file.group_ends, &file.header_bodies, declaration)?;
    let end = file.group_ends[body]? - 1;
    let mut names = BTreeSet::new();
    let mut occupied = BTreeSet::new();
    let mut complete = true;
    let mut index = body + 1;
    while index < end {
        while index < end && tokens[index].is_punct('#') {
            let open = opaque_group_open(tokens, index)?;
            index = file.group_ends[open]?;
        }
        let name = tokens.get(index)?.ident()?;
        let disabled = macro_item_disabled(tokens, index);
        let proven = nominal_attributes_preserve_binding(tokens, index);
        if !disabled {
            occupied.insert(name);
            complete &= proven;
            complete &= tokens
                .get(index + 1)
                .is_some_and(|token| matches!(token.kind, Tok::Punct(',' | '=' | '(' | '{' | '}')));
        }
        if tokens
            .get(index + 1)
            .is_some_and(|token| token.is_punct('{'))
            && proven
            && !disabled
        {
            names.insert(name);
        }
        index += 1;
        while index < end && !tokens[index].is_punct(',') {
            if matches!(tokens[index].kind, Tok::Punct('(' | '[' | '{')) {
                index = file.group_ends[index]?;
            } else if let Some(close) = matches_angle_end(file, index, end) {
                index = close;
            } else {
                index += 1;
            }
        }
        index += usize::from(index < end);
    }
    Some(EnumVariants {
        named: names,
        occupied,
        complete,
    })
}

enum TypeBinding<'a> {
    Alias(TypeAlias),
    RatatuiBuffer,
    Nominal,
    NominalEnum(EnumVariants<'a>),
    InlineModule(usize),
    FileModule(FileModule),
    Import(ImportPath<'a>),
    Unresolved,
    UnresolvedImport,
}

impl TypeBinding<'_> {
    fn is_nominal(&self) -> bool {
        matches!(self, Self::Nominal | Self::NominalEnum(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BufferReference {
    Rename,
    FieldPattern,
}

#[derive(Clone)]
struct ImportPath<'a> {
    segments: Vec<&'a str>,
    absolute: bool,
}

type ExplicitState<'a> = (
    usize,
    bool,
    bool,
    VecDeque<&'a str>,
    BTreeSet<(usize, &'a str)>,
);

struct GlobPath<'a> {
    path: ImportPath<'a>,
    public: Option<bool>,
}

struct DeferredMacroImport<'a> {
    name: &'a str,
    leaf: PathLeaf<'a>,
    visibility: Option<bool>,
}

enum GlobVisit {
    Enter(usize, bool),
    Exit(usize, bool),
}

enum MacroGlobVisit {
    Enter(usize, bool, bool),
    Exit(usize, bool, bool),
}

enum GlobTarget<'s, 'a> {
    Module(usize),
    Enum(usize, &'a str, &'s EnumVariants<'a>),
}

enum GlobLookup<'s, 'a> {
    Found(usize, &'s TypeBinding<'a>),
    Absent,
    Unknown,
}

enum GlobNominalTarget<'s, 'a> {
    Binding(usize, &'s TypeBinding<'a>),
    Variant(usize, &'a str, &'a str),
    Unknown,
}

enum VariantLookup {
    Named,
    Absent,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GlobIdentity<'a> {
    Binding(usize, &'a str),
    Variant(usize, &'a str, &'a str),
}

#[derive(Default)]
struct GlobPaths<'a> {
    known: Vec<GlobPath<'a>>,
    unknown: bool,
}

#[derive(Clone, Copy)]
struct FileModule {
    source: usize,
    directory: usize,
    matches_textual: bool,
    declaration: usize,
    explicit: bool,
}

#[derive(Default)]
struct TextualMacros<'a> {
    first_names: BTreeMap<&'a str, usize>,
    conditional_names: BTreeMap<&'a str, usize>,
    unknown_at: Option<usize>,
    standard_matches: Vec<(usize, StandardMacroRoot)>,
    parent: Option<(usize, usize)>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ExportActivity {
    #[default]
    Active,
    Disabled,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum InheritedParameters {
    #[default]
    None,
    Unknown,
}

#[derive(Default)]
struct TypeScope<'a> {
    source: usize,
    parent: Option<usize>,
    module: usize,
    module_parent: Option<usize>,
    directory: Option<usize>,
    self_receiver: Option<ImplReceiver>,
    inherited_type_parameters: InheritedParameters,
    guard_origin: Option<usize>,
    bindings: BTreeMap<&'a str, TypeBinding<'a>>,
    local_functions: BTreeSet<&'a str>,
    unclassified_types: BTreeSet<&'a str>,
    import_candidates: BTreeMap<&'a str, Vec<ImportPath<'a>>>,
    renamed: Vec<(&'a str, u32, usize)>,
    imports: Vec<PathLeaf<'a>>,
    macro_import_visibility: BTreeMap<&'a str, Option<bool>>,
    standard_matches_visibility: BTreeMap<&'a str, Option<bool>>,
    standard_include_visibility: BTreeMap<&'a str, Option<bool>>,
    glob_import: bool,
    glob_paths: GlobPaths<'a>,
    public_bindings: BTreeSet<&'a str>,
    uncertain_visibility: BTreeSet<&'a str>,
    conditional_roots: BTreeSet<&'a str>,
    conditional_extern_roots: BTreeSet<&'a str>,
    matches_imported: MatchesImport,
    named_matches_imports: BTreeMap<&'a str, MatchesImport>,
    named_include_imports: BTreeMap<&'a str, MatchesImport>,
    aliased_matches_imports: BTreeMap<&'a str, (&'a str, bool)>,
    aliased_include_imports: BTreeMap<&'a str, (&'a str, bool)>,
    deferred_macro_imports: Vec<DeferredMacroImport<'a>>,
    unknown_macro_imports: BTreeSet<&'a str>,
    macro_forwarders: BTreeMap<&'a str, Vec<(usize, ForwardedFragment)>>,
    matches_textual: bool,
    textual_macros: TextualMacros<'a>,
    potential_macro_exports: BTreeSet<&'a str>,
    export_activity: ExportActivity,
    matches_to_parent: bool,
    extern_macro_roots: [Option<bool>; 2],
    extern_roots: BTreeMap<&'a str, Option<&'a str>>,
    generated_extern_roots: BTreeSet<&'a str>,
    generated_buffers: BTreeSet<&'a str>,
    standard_extern_aliases: BTreeMap<&'a str, Option<StandardMacroRoot>>,
    local_extern_aliases: BTreeMap<&'a str, bool>,
}

impl<'a> TypeScope<'a> {
    fn record_textual_macro(&mut self, tokens: &[Token], name: &'a str, index: usize) {
        if has_macro_attribute(tokens, index - 1, |attribute| {
            !inert_lint_attribute(attribute)
                && !cfg_always_active(attribute)
                && !module_metadata_attribute(attribute)
                && !attribute.first().is_some_and(|name| name.is_keyword("cfg"))
        }) {
            self.potential_macro_exports.insert(name);
        }
        let conditional = macro_conditionally_active(tokens, index - 1);
        let names = if conditional {
            &mut self.textual_macros.conditional_names
        } else {
            &mut self.textual_macros.first_names
        };
        names.entry(name).or_insert(index);
    }

    fn record_macro_forwarder(
        &mut self,
        file: &ScreenFile<'_>,
        name: &'a str,
        index: usize,
        open: usize,
        end: usize,
    ) {
        let fragment = if !has_macro_attribute(&file.tokens, index - 1, |attribute| {
            !inert_lint_attribute(attribute)
        }) && file.group_ends[open].is_some()
        {
            forwarded_fragment(file, open..end)
        } else {
            ForwardedFragment::Other
        };
        self.macro_forwarders
            .entry(name)
            .or_default()
            .push((index, fragment));
    }

    fn bind(&mut self, name: &'a str, binding: TypeBinding<'a>) {
        use std::collections::btree_map::Entry;

        match self.bindings.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(binding);
            }
            Entry::Occupied(mut entry) => match (entry.get(), &binding) {
                (TypeBinding::Import(_), TypeBinding::UnresolvedImport) => {}
                (TypeBinding::UnresolvedImport, TypeBinding::Import(_)) => {
                    entry.insert(binding);
                }
                (
                    TypeBinding::Import(_) | TypeBinding::UnresolvedImport,
                    TypeBinding::Import(_) | TypeBinding::UnresolvedImport,
                ) => {
                    entry.insert(TypeBinding::UnresolvedImport);
                }
                _ => {
                    entry.insert(TypeBinding::Unresolved);
                }
            },
        }
    }

    fn import(&mut self, tokens: &'a [Token], index: usize) -> usize {
        let mut position = index + 1;
        let mut paths = Vec::new();
        path_tree(tokens, &mut position, &[], None, false, &mut paths);
        self.imports.extend(paths.iter().cloned());
        if macro_item_disabled(tokens, index) {
            return position;
        }
        let attributed = has_outer_attribute(tokens, index);
        let macro_attributed = attributed
            && has_macro_attribute(tokens, index, |attribute| {
                !inert_lint_attribute(attribute) && !cfg_always_active(attribute)
            });
        for mut path in paths {
            let absolute = path.absolute;
            let segments = path.segments.as_slice();
            let name = match (path.rename, segments) {
                (Some((name, _)), _) => name,
                (None, [.., "*"]) => {
                    self.glob_import = true;
                    if macro_attributed {
                        self.glob_paths.unknown = true;
                    } else {
                        path.segments.pop();
                        self.glob_paths.known.push(GlobPath {
                            path: ImportPath {
                                segments: path.segments,
                                absolute,
                            },
                            public: glob_visibility(tokens, index),
                        });
                    }
                    continue;
                }
                (None, [.., name, "self"] | [.., name]) => *name,
                _ => continue,
            };
            let visibility = if macro_attributed {
                None
            } else {
                glob_visibility(tokens, index)
            };
            self.macro_import_visibility
                .entry(name)
                .and_modify(|current| {
                    *current = match (*current, visibility) {
                        (Some(true), _) | (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    };
                })
                .or_insert(visibility);
            if name == "matches" {
                self.matches_imported =
                    self.matches_imported
                        .include(segments, absolute, macro_attributed);
            } else {
                let entry = self.named_matches_imports.entry(name).or_default();
                *entry = entry.include(segments, absolute, macro_attributed);
            }
            let entry = self.named_include_imports.entry(name).or_default();
            *entry = entry.include_macro(segments, absolute, macro_attributed, "include");
            if macro_attributed {
                self.unknown_macro_imports.insert(name);
            }
            if !macro_attributed
                && (matches!(segments, ["std" | "core", "matches" | "include"])
                    || matches!(segments, [_, "matches" | "include"]))
            {
                self.deferred_macro_imports.push(DeferredMacroImport {
                    name,
                    leaf: path,
                    visibility,
                });
                continue;
            }
            let binding = match segments {
                _ if !macro_attributed => {
                    if let Some(rename) = path.rename {
                        self.renamed.push((rename.0, rename.1, path.terminal));
                    }
                    if matches!(segments, [_, .., "self"]) {
                        path.segments.pop();
                    }
                    self.import_candidates
                        .entry(name)
                        .or_default()
                        .push(ImportPath {
                            segments: path.segments.clone(),
                            absolute,
                        });
                    TypeBinding::Import(ImportPath {
                        segments: path.segments,
                        absolute,
                    })
                }
                _ => TypeBinding::UnresolvedImport,
            };
            if glob_visible(tokens, index) && !macro_attributed {
                self.public_bindings.insert(name);
            } else if glob_visibility(tokens, index).is_none() || macro_attributed {
                self.uncertain_visibility.insert(name);
            }
            self.bind(name, binding);
        }
        position
    }

    fn bind_item(
        &mut self,
        file: &'a ScreenFile<'_>,
        index: usize,
        file_module: Option<FileModule>,
    ) {
        let tokens = &file.tokens;
        if tokens[index].is_keyword("trait")
            && let Some(name) = tokens.get(index + 1).and_then(Token::ident)
        {
            self.unclassified_types.insert(name);
        }
        if tokens[index].is_keyword("fn")
            && let Some(name) = tokens.get(index + 1).and_then(Token::ident)
        {
            match executable_item_anchor(tokens, index) {
                Some(anchor) if macro_item_disabled(tokens, anchor) => {}
                Some(anchor)
                    if !has_macro_attribute(tokens, anchor, |attribute| {
                        !(inert_lint_attribute(attribute)
                            || cfg_always_active(attribute)
                            || inline_function_attribute(attribute))
                    }) =>
                {
                    self.local_functions.insert(name);
                }
                _ => {
                    self.unclassified_types.insert(name);
                }
            }
        }
        if ["mod", "type", "struct", "enum", "union"]
            .iter()
            .any(|keyword| tokens[index].is_keyword(keyword))
            && macro_item_disabled(tokens, index)
        {
            return;
        }
        if tokens[index].is_keyword("extern")
            && tokens
                .get(index + 1)
                .is_some_and(|token| token.is_keyword("crate"))
        {
            self.bind_extern_macro_root(tokens, index);
            if !macro_item_disabled(tokens, index)
                && let Some(source) = tokens.get(index + 2).and_then(Token::ident)
            {
                let name = if tokens
                    .get(index + 3)
                    .is_some_and(|token| token.is_keyword("as"))
                {
                    tokens.get(index + 4).and_then(Token::ident)
                } else {
                    Some(source)
                };
                if let Some(name) = name {
                    self.conditional_extern_roots.extend(
                        (source == "self" && !extern_binding_preserved(tokens, index))
                            .then_some(name),
                    );
                    self.extern_roots
                        .insert(name, (source != "self").then_some(source));
                    let root = proven_standard_extern_root(tokens, index, source);
                    self.standard_extern_aliases
                        .entry(name)
                        .and_modify(|known| *known = None)
                        .or_insert(root);
                    let local = source == "self" && extern_binding_preserved(tokens, index);
                    self.local_extern_aliases
                        .entry(name)
                        .and_modify(|known| *known = false)
                        .or_insert(local);
                }
            }
            return;
        }
        let Some(name) = tokens.get(index + 1).and_then(Token::ident) else {
            return;
        };
        if (tokens[index].is_keyword("mod") && uncertain_module_binding(tokens, index))
            || (["type", "struct", "enum", "union"]
                .iter()
                .any(|keyword| tokens[index].is_keyword(keyword))
                && uncertain_type_binding(tokens, index))
        {
            self.conditional_roots.insert(name);
        }
        let binding = match tokens[index].ident() {
            Some("type") => TypeAlias::parse(tokens, index, self.source)
                .map_or(TypeBinding::Unresolved, TypeBinding::Alias),
            Some("enum") if nominal_attributes_preserve_binding(tokens, index) => {
                enum_named_variants(file, index)
                    .map_or(TypeBinding::Unresolved, TypeBinding::NominalEnum)
            }
            Some("struct" | "union") if nominal_attributes_preserve_binding(tokens, index) => {
                TypeBinding::Nominal
            }
            Some("struct" | "enum" | "union") => TypeBinding::Unresolved,
            Some("mod") if tokens.get(index + 2).is_some_and(|t| t.is_punct(';')) => {
                file_module.map_or(TypeBinding::Unresolved, TypeBinding::FileModule)
            }
            _ => return,
        };
        let attributed = match &binding {
            TypeBinding::Nominal | TypeBinding::NominalEnum(_) => {
                !nominal_attributes_preserve_binding(tokens, index)
            }
            TypeBinding::FileModule(_) => matches!(
                module_path_attribute(tokens, index),
                ModulePathAttr::Unknown
            ),
            _ => has_macro_attribute(tokens, index, |attribute| !inert_lint_attribute(attribute)),
        };
        if glob_visible(tokens, index) && !attributed {
            self.public_bindings.insert(name);
        } else if glob_visibility(tokens, index).is_none() || attributed {
            self.uncertain_visibility.insert(name);
        }
        self.bind(name, binding);
    }

    fn bind_extern_macro_root(&mut self, tokens: &[Token], index: usize) {
        let Some(source) = tokens.get(index + 2).and_then(Token::ident) else {
            return;
        };
        let name = if tokens
            .get(index + 3)
            .is_some_and(|token| token.is_keyword("as"))
        {
            tokens.get(index + 4).and_then(Token::ident)
        } else {
            Some(source)
        };
        let Some(root) = name.and_then(StandardMacroRoot::from_name) else {
            return;
        };
        if !macro_item_disabled(tokens, index) {
            self.extern_macro_roots[root as usize] = Some(
                StandardMacroRoot::from_name(source).is_some()
                    && !has_macro_attribute(tokens, index, |attribute| {
                        !inert_lint_attribute(attribute) && !extern_macro_use_attribute(attribute)
                    }),
            );
        }
    }
}

fn group_start(tokens: &[Token], close: usize, left: char, right: char) -> Option<usize> {
    let mut depth = 0;
    for (index, token) in tokens.get(..close)?.iter().enumerate().rev() {
        if token.is_punct(right) {
            depth += 1;
        } else if token.is_punct(left) {
            if depth == 0 {
                return Some(index);
            }
            depth -= 1;
        }
    }
    None
}

fn before_visibility(tokens: &[Token], item: usize) -> usize {
    let mut end = item;
    if tokens
        .get(end.wrapping_sub(1))
        .is_some_and(|t| t.is_punct(')'))
        && let Some(open) = group_start(tokens, end - 1, '(', ')')
        && tokens
            .get(open.wrapping_sub(1))
            .is_some_and(|t| t.is_ident("pub"))
    {
        end = open - 1;
    } else if tokens
        .get(end.wrapping_sub(1))
        .is_some_and(|t| t.is_ident("pub"))
    {
        end -= 1;
    }
    end
}

fn glob_visible(tokens: &[Token], item: usize) -> bool {
    glob_visibility(tokens, item) == Some(true)
}

fn glob_visibility(tokens: &[Token], item: usize) -> Option<bool> {
    let start = before_visibility(tokens, item);
    if start == item {
        Some(false)
    } else if tokens[start].is_keyword("pub")
        && (start + 1 == item
            || (start + 4 == item
                && tokens[start + 1].is_punct('(')
                && tokens[start + 2].is_keyword("crate")
                && tokens[start + 3].is_punct(')')))
    {
        Some(true)
    } else {
        None
    }
}

fn outer_attribute_before(tokens: &[Token], end: usize) -> Option<Range<usize>> {
    let close = end.checked_sub(1)?;
    if !tokens.get(close)?.is_punct(']') {
        return None;
    }
    let start = group_start(tokens, close, '[', ']')?.checked_sub(1)?;
    tokens[start].is_punct('#').then_some(start..end)
}

fn has_outer_attribute(tokens: &[Token], item: usize) -> bool {
    outer_attribute_before(tokens, before_visibility(tokens, item)).is_some()
}

fn uncertain_module_binding(tokens: &[Token], item: usize) -> bool {
    has_macro_attribute(tokens, item, |attribute| {
        !cfg_always_active(attribute)
            && !inert_lint_attribute(attribute)
            && !macro_use_attribute(attribute)
            && !module_metadata_attribute(attribute)
            && !matches!(attribute, [name, equals, literal]
                if name.is_keyword("path") && equals.is_punct('=')
                    && literal.ordinary_string && literal.string().is_some())
    })
}

fn uncertain_type_binding(tokens: &[Token], item: usize) -> bool {
    has_macro_attribute(tokens, item, |attribute| {
        !cfg_always_active(attribute)
            && !inert_lint_attribute(attribute)
            && !module_metadata_attribute(attribute)
            && !type_metadata_attribute(attribute)
    })
}

fn type_metadata_attribute(attribute: &[Token]) -> bool {
    let Some(name) = attribute.first() else {
        return false;
    };
    if attribute.len() == 1 {
        return name.is_keyword("must_use") || name.is_keyword("non_exhaustive");
    }
    if name.is_keyword("must_use") && attribute[1].is_punct('=') {
        return attribute.len() >= 3;
    }
    (name.is_keyword("derive") || name.is_keyword("repr"))
        && attribute[1].is_punct('(')
        && closing(attribute, 1) + 1 == attribute.len()
}

fn module_metadata_attribute(attribute: &[Token]) -> bool {
    let Some(name) = attribute.first() else {
        return false;
    };
    if attribute.len() == 1 {
        return name.is_keyword("deprecated") || name.is_keyword("no_implicit_prelude");
    }
    if !name.is_keyword("doc") && !name.is_keyword("deprecated") {
        return false;
    }
    if attribute[1].is_punct('=') {
        return attribute.len() >= 3;
    }
    attribute[1].is_punct('(') && closing(attribute, 1) + 1 == attribute.len()
}

fn inert_module_metadata(attribute: &[Token]) -> bool {
    module_metadata_attribute(attribute)
        && !attribute
            .first()
            .is_some_and(|token| token.is_keyword("no_implicit_prelude"))
}

fn proven_standard_extern_root(
    tokens: &[Token],
    item: usize,
    source: &str,
) -> Option<StandardMacroRoot> {
    let root = StandardMacroRoot::from_name(source)?;
    extern_binding_preserved(tokens, item).then_some(root)
}

fn extern_binding_preserved(tokens: &[Token], item: usize) -> bool {
    !has_macro_attribute(tokens, item, |attribute| {
        !inert_lint_attribute(attribute)
            && !cfg_always_active(attribute)
            && !extern_macro_use_attribute(attribute)
            && !module_metadata_attribute(attribute)
    })
}

enum ModulePathAttr<'a> {
    Absent,
    Known(&'a str),
    Unknown,
}

fn module_path_attribute(tokens: &[Token], item: usize) -> ModulePathAttr<'_> {
    let mut end = before_visibility(tokens, item);
    let mut path = None;
    while let Some(attribute) = outer_attribute_before(tokens, end) {
        let inner = &tokens[attribute.start + 2..attribute.end - 1];
        if let [name, equals, literal] = inner
            && name.is_keyword("path")
            && equals.is_punct('=')
            && literal.ordinary_string
            && let Some(value) = literal.string()
        {
            if path.replace(value).is_some() {
                return ModulePathAttr::Unknown;
            }
        } else if !inert_lint_attribute(inner)
            && !cfg_always_active(inner)
            && !inert_module_metadata(inner)
        {
            return ModulePathAttr::Unknown;
        }
        end = attribute.start;
    }
    path.map_or(ModulePathAttr::Absent, ModulePathAttr::Known)
}

fn cfg_always_active(attribute: &[Token]) -> bool {
    matches!(attribute, [cfg, outer, all, inner, inner_end, outer_end]
        if cfg.is_keyword("cfg") && outer.is_punct('(') && all.is_keyword("all")
            && inner.is_punct('(') && inner_end.is_punct(')') && outer_end.is_punct(')'))
}

fn has_macro_attribute(
    tokens: &[Token],
    declaration: usize,
    recognizes: impl Fn(&[Token]) -> bool,
) -> bool {
    let mut boundary = before_visibility(tokens, declaration);
    while let Some(attribute) = outer_attribute_before(tokens, boundary) {
        if recognizes(&tokens[attribute.start + 2..attribute.end - 1]) {
            return true;
        }
        boundary = attribute.start;
    }
    false
}

fn imports_macro_rules(tokens: &[Token], declaration: usize) -> bool {
    has_macro_attribute(tokens, declaration, macro_use_attribute)
}

fn macro_use_attribute(attribute: &[Token]) -> bool {
    matches!(attribute, [name] if name.is_keyword("macro_use"))
}

fn extern_macro_use_attribute(attribute: &[Token]) -> bool {
    match attribute {
        [name, open, .., close] => {
            name.is_keyword("macro_use") && open.is_punct('(') && close.is_punct(')')
        }
        _ => macro_use_attribute(attribute),
    }
}

fn standard_matches_macro_use(attribute: &[Token]) -> bool {
    matches!(attribute, [name, open, matches, close]
        if name.is_keyword("macro_use") && open.is_punct('(')
            && matches.is_ident("matches") && close.is_punct(')'))
}

fn inert_lint_attribute(attribute: &[Token]) -> bool {
    let [name, open, .., close] = attribute else {
        return false;
    };
    matches!(
        name.ident(),
        Some("allow" | "warn" | "deny" | "forbid" | "expect")
    ) && open.is_punct('(')
        && close.is_punct(')')
}

fn macro_item_disabled(tokens: &[Token], declaration: usize) -> bool {
    has_macro_attribute(tokens, declaration, |attribute| {
        let [cfg, outer, any, inner, inner_close, outer_close] = attribute else {
            return false;
        };
        cfg.is_keyword("cfg")
            && outer.is_punct('(')
            && any.is_keyword("any")
            && inner.is_punct('(')
            && inner_close.is_punct(')')
            && outer_close.is_punct(')')
    })
}

fn macro_conditionally_active(tokens: &[Token], declaration: usize) -> bool {
    has_macro_attribute(tokens, declaration, |attribute| {
        attribute
            .first()
            .is_some_and(|token| token.is_keyword("cfg") || token.is_keyword("cfg_attr"))
            && !cfg_always_active(attribute)
    })
}

fn nominal_attributes_preserve_binding(tokens: &[Token], item: usize) -> bool {
    let mut end = before_visibility(tokens, item);
    while let Some(attribute) = outer_attribute_before(tokens, end) {
        let inner = &tokens[attribute.start + 2..attribute.end - 1];
        if type_metadata_attribute(inner)
            || (inner
                .first()
                .is_some_and(|name| name.is_keyword("deprecated"))
                && module_metadata_attribute(inner))
        {
            end = attribute.start;
            continue;
        }
        let [name, input, ..] = inner else {
            return false;
        };
        if !matches!(
            name.ident(),
            Some("derive" | "repr" | "allow" | "warn" | "deny" | "forbid" | "expect")
        ) || !input.is_punct('(')
            || closing(inner, 1) + 1 != inner.len()
        {
            return false;
        }
        end = attribute.start;
    }
    true
}

fn opaque_group_open(tokens: &[Token], index: usize) -> Option<usize> {
    let token = &tokens[index];
    if token.is_punct('#') {
        let open = index + 1 + usize::from(tokens.get(index + 1)?.is_punct('!'));
        return tokens.get(open)?.is_punct('[').then_some(open);
    }
    if !token.is_punct('!') || tokens.get(index.checked_sub(1)?)?.ident().is_none() {
        return None;
    }
    let open = index + 1 + usize::from(tokens[index - 1].is_ident("macro_rules"));
    let next = tokens.get(open)?;
    ['(', '[', '{']
        .iter()
        .any(|&c| next.is_punct(c))
        .then_some(open)
}

#[derive(Clone, Copy)]
enum ScopePosition {
    Rust(usize),
    Opaque(usize),
    MatchesPattern(usize, usize, MatchesMacro),
}

#[derive(Clone, Copy)]
enum MatchesMacro {
    Prelude,
    Absolute(StandardMacroRoot),
    Relative(StandardMacroRoot, usize),
    Named(usize),
    Qualified(usize, usize, bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StandardMacroRoot {
    Core,
    Std,
}

impl StandardMacroRoot {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "core" => Some(Self::Core),
            "std" => Some(Self::Std),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Std => "std",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MatchesImport {
    #[default]
    Absent,
    Standard(StandardMacroRoot),
    RelativeStandard(StandardMacroRoot),
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MacroGlobLookup {
    Absent,
    Standard,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MacroLookup {
    Unqualified,
    QualifiedMatches,
    QualifiedInclude,
}

impl MatchesImport {
    fn include(self, segments: &[&str], absolute: bool, attributed: bool) -> Self {
        self.include_macro(segments, absolute, attributed, "matches")
    }

    fn include_macro(
        self,
        segments: &[&str],
        absolute: bool,
        attributed: bool,
        macro_name: &str,
    ) -> Self {
        let root = match (segments, attributed) {
            ([name, terminal], false) if *terminal == macro_name => {
                StandardMacroRoot::from_name(name)
            }
            _ => None,
        };
        let observed = match (root, absolute) {
            (Some(root), true) => Self::Standard(root),
            (Some(root), false) => Self::RelativeStandard(root),
            (None, _) => Self::Unknown,
        };
        if self == Self::Absent || self == observed {
            observed
        } else {
            Self::Unknown
        }
    }
}

fn file_may_supply_matches(tokens: &[Token], ends: &[Option<usize>]) -> bool {
    let mut index = 0;
    while index < tokens.len() {
        let Some(open) = opaque_group_open(tokens, index) else {
            index += 1;
            continue;
        };
        if tokens[index].is_punct('#') {
            let Some(end) = ends[open] else {
                return true;
            };
            let attribute = &tokens[open + 1..end - 1];
            if !attribute
                .first()
                .is_some_and(|token| token.is_keyword("cfg"))
                && !inert_lint_attribute(attribute)
            {
                return true;
            }
        } else if !tokens[index - 1].is_keyword("macro_rules")
            || tokens[index + 1].is_ident("matches")
        {
            return true;
        }
        index = ends[open].unwrap_or(tokens.len());
    }
    false
}

fn expression_path_boundary(token: Option<&Token>) -> bool {
    token.is_none_or(|token| {
        token.ident().is_none()
            || KEYWORDS_BEFORE_PATH
                .iter()
                .chain(&["if", "while", "match", "break", "yield"])
                .any(|keyword| token.is_keyword(keyword))
    })
}

fn matches_macro(tokens: &[Token], bang: usize) -> Option<MatchesMacro> {
    let name = bang.checked_sub(1)?;
    if !tokens[bang].is_punct('!') {
        return None;
    }
    if !is_path_separator(tokens, name.wrapping_sub(2)) {
        if tokens[name].is_ident("matches") {
            return Some(MatchesMacro::Prelude);
        }
        return (!is_path_separator(tokens, name.wrapping_sub(2))
            && tokens[name].ident().is_some())
        .then_some(MatchesMacro::Named(name));
    }
    let mut root_start = name.checked_sub(3)?;
    tokens[root_start].ident()?;
    while is_path_separator(tokens, root_start.wrapping_sub(2))
        && tokens
            .get(root_start.wrapping_sub(3))
            .is_some_and(|token| !expression_path_boundary(Some(token)))
    {
        root_start -= 3;
    }
    let root = tokens[root_start].ident()?;
    let absolute = is_path_separator(tokens, root_start.wrapping_sub(2));
    if absolute && !expression_path_boundary(tokens.get(root_start.wrapping_sub(3))) {
        return None;
    }
    if root_start + 3 != name || !tokens[name].is_ident("matches") {
        return Some(MatchesMacro::Qualified(root_start, name, absolute));
    }
    Some(match (StandardMacroRoot::from_name(root), absolute) {
        (Some(root), true) => MatchesMacro::Absolute(root),
        (Some(root), false) => MatchesMacro::Relative(root, root_start),
        (None, _) => MatchesMacro::Qualified(root_start, name, absolute),
    })
}

fn matches_pattern(file: &ScreenFile<'_>, arguments: Range<usize>) -> Option<Range<usize>> {
    let tokens = &file.tokens;
    let close = arguments.end - 1;
    let mut index = arguments.start + 1;
    let mut top_level = std::iter::from_fn(|| {
        let current = index;
        let token = tokens.get(current).filter(|_| current < close)?;
        index = if matches!(token.kind, Tok::Punct('(' | '[' | '{')) {
            file.group_ends[current]
                .filter(|&end| end <= close)
                .unwrap_or(close)
        } else {
            matches_angle_end(file, current, close).unwrap_or(current + 1)
        };
        Some(current)
    });
    let separator = matches_scrutinee_end(tokens, &mut top_level)?;
    let start = separator + 1;
    let end = top_level
        .find(|&at| tokens[at].is_keyword("if") || tokens[at].is_punct(','))
        .unwrap_or(close);
    (start < end).then_some(start..end)
}

fn matches_scrutinee(file: &ScreenFile<'_>, arguments: Range<usize>) -> Option<Range<usize>> {
    let tokens = &file.tokens;
    let close = arguments.end - 1;
    let start = arguments.start + 1;
    let mut index = start;
    let mut top_level = std::iter::from_fn(|| {
        let current = index;
        let token = tokens.get(current).filter(|_| current < close)?;
        index = if matches!(token.kind, Tok::Punct('(' | '[' | '{')) {
            file.group_ends[current]
                .filter(|&end| end <= close)
                .unwrap_or(close)
        } else {
            matches_angle_end(file, current, close).unwrap_or(current + 1)
        };
        Some(current)
    });
    let end = matches_scrutinee_end(tokens, &mut top_level)?;
    (start < end).then_some(start..end)
}

fn matches_scrutinee_end(
    tokens: &[Token],
    top_level: &mut impl Iterator<Item = usize>,
) -> Option<usize> {
    let mut starts_operand = true;
    while let Some(index) = top_level.next() {
        let token = &tokens[index];
        if token.is_punct(',') {
            return Some(index);
        }
        if token.joins_next_pipe {
            top_level.next()?;
            starts_operand = true;
            continue;
        }
        if starts_operand && token.is_punct('|') {
            top_level.find(|&at| tokens[at].is_punct('|'))?;
            continue;
        }
        starts_operand = matches!(
            token.kind,
            Tok::Punct('|' | '&' | '^' | '=' | '!' | '+' | '-' | '*' | '/' | '%')
        ) || [
            "if", "while", "match", "return", "break", "yield", "move", "async",
        ]
        .iter()
        .any(|keyword| token.is_keyword(keyword));
    }
    None
}

fn matches_angle_end(file: &ScreenFile<'_>, open: usize, limit: usize) -> Option<usize> {
    let tokens = &file.tokens;
    if !tokens[open].is_punct('<') {
        return None;
    }
    let end = file.group_ends[open]?;
    (end <= limit
        && (is_path_separator(tokens, open.wrapping_sub(2)) || is_path_separator(tokens, end)))
    .then_some(end)
}

fn mark_matches_pattern(
    file: &ScreenFile<'_>,
    arguments: Range<usize>,
    position: ScopePosition,
    has_self_receiver: bool,
    enclosing: &mut [Option<ScopePosition>],
) {
    let Some(pattern) = matches_pattern(file, arguments) else {
        return;
    };
    mark_pattern(file, pattern, position, has_self_receiver, enclosing);
}

fn mark_pattern(
    file: &ScreenFile<'_>,
    pattern: Range<usize>,
    position: ScopePosition,
    has_self_receiver: bool,
    enclosing: &mut [Option<ScopePosition>],
) {
    let mut index = pattern.start;
    while index < pattern.end {
        if let Some(open) = opaque_group_open(&file.tokens, index) {
            index = file.group_ends[open].unwrap_or(pattern.end);
            continue;
        }
        if let Some(end) = matches_angle_end(file, index, pattern.end) {
            index = end;
            continue;
        }
        let token = &file.tokens[index];
        if token.ident().is_some()
            && is_path_separator(&file.tokens, index + 1)
            && file
                .tokens
                .get(index + 3)
                .is_some_and(|open| open.is_punct('<'))
            && let Some(end) = file.group_ends[index + 3]
            && end < pattern.end
            && file.tokens[end].is_punct('{')
        {
            enclosing[index] = Some(position);
            let mut argument = index + 4;
            while argument < end - 1 {
                if let Some(open) = opaque_group_open(&file.tokens, argument) {
                    argument = file.group_ends[open].unwrap_or(end);
                    continue;
                }
                if file.tokens[argument].is_punct('{') {
                    argument = file.group_ends[argument].unwrap_or(end);
                    continue;
                }
                if has_self_receiver && file.tokens[argument].is_keyword("Self") {
                    enclosing[argument] = Some(position);
                }
                argument += 1;
            }
        }
        if token.ident().is_some()
            && (has_self_receiver || !token.is_keyword("Self"))
            && file
                .tokens
                .get(index + 1)
                .is_some_and(|open| open.is_punct('{'))
        {
            enclosing[index] = Some(position);
        }
        index += 1;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ImplReceiver {
    ident: usize,
    arguments: Option<usize>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum MacroLiteral<'a> {
    Empty,
    Identifier(Cow<'a, str>),
    Number(&'a str),
}

fn macro_identifier(name: &str) -> Cow<'_, str> {
    Cow::Borrowed(name)
}

fn macro_literal(tokens: &[Token]) -> Option<MacroLiteral<'_>> {
    match tokens {
        [] => Some(MacroLiteral::Empty),
        [
            Token {
                kind: Tok::Ident(name),
                ..
            },
        ] => Some(MacroLiteral::Identifier(macro_identifier(name))),
        [number] => number.number().map(MacroLiteral::Number),
        _ => None,
    }
}

struct LocalMacroTemplate<'a> {
    receiver: ImplReceiver,
    transcribers: BTreeMap<MacroLiteral<'a>, Range<usize>>,
}

#[derive(Default)]
struct LocalMacroTemplates<'a> {
    active: BTreeMap<Cow<'a, str>, LocalMacroTemplate<'a>>,
    undo: Vec<(Cow<'a, str>, Option<LocalMacroTemplate<'a>>)>,
    blocks: Vec<(usize, usize)>,
    last_import: usize,
}

struct LocalIncludeTemplate<'a> {
    scope: usize,
    declaration: usize,
    arms: BTreeMap<MacroLiteral<'a>, Vec<LocalMacroSite<'a>>>,
}

#[derive(Clone)]
enum LocalMacroSite<'a> {
    Reference(usize),
    Extern(usize),
    BufferImport { path: ImportPath<'a>, name: usize },
    WorkLimit(usize),
}

impl LocalMacroSite<'_> {
    fn token(&self) -> usize {
        match self {
            Self::Reference(index) | Self::Extern(index) | Self::WorkLimit(index) => *index,
            Self::BufferImport { name, .. } => *name,
        }
    }
}

#[derive(Default)]
struct LocalIncludeTemplates<'a> {
    active: BTreeMap<Cow<'a, str>, LocalIncludeTemplate<'a>>,
    undo: Vec<(Cow<'a, str>, Option<LocalIncludeTemplate<'a>>)>,
    blocks: Vec<(usize, usize)>,
    last_import: usize,
    seen: BTreeSet<(usize, usize, usize)>,
    remaining: Option<usize>,
    overflow_at: Option<usize>,
}

impl<'a> LocalIncludeTemplates<'a> {
    fn observe_paths(
        &mut self,
        file: &'a ScreenFile<'_>,
        bang: usize,
        group: Range<usize>,
        scope: usize,
        roots: &BTreeMap<String, DependencyRoot>,
    ) -> Vec<(usize, LocalMacroSite<'a>)> {
        self.observe(file, bang, group, scope, |file, range| {
            local_path_sites(file, range, roots)
        })
    }

    fn enter_block(&mut self) {
        self.blocks.push((self.undo.len(), self.last_import));
    }

    fn leave_block(&mut self) {
        let Some((start, last_import)) = self.blocks.pop() else {
            return;
        };
        self.last_import = last_import;
        for (name, previous) in self.undo.drain(start..).rev() {
            if let Some(previous) = previous {
                self.active.insert(name, previous);
            } else {
                self.active.remove(name.as_ref());
            }
        }
    }

    fn observe_import(&mut self, token: usize) {
        self.last_import = token;
    }

    fn observe(
        &mut self,
        file: &'a ScreenFile<'_>,
        bang: usize,
        group: Range<usize>,
        scope: usize,
        sites_in: impl Fn(&'a ScreenFile<'_>, Range<usize>) -> Vec<LocalMacroSite<'a>>,
    ) -> Vec<(usize, LocalMacroSite<'a>)> {
        if self.overflow_at.is_some() {
            return Vec::new();
        }
        let tokens = &file.tokens;
        let Some(name_index) = bang.checked_sub(1) else {
            return Vec::new();
        };
        if tokens[name_index].is_keyword("macro_rules") {
            if macro_item_disabled(tokens, name_index) {
                return Vec::new();
            }
            let Some(name) = tokens.get(name_index + 2).and_then(Token::ident) else {
                return Vec::new();
            };
            let name = macro_identifier(name);
            let previous = self.active.remove(name.as_ref());
            let mut arms = BTreeMap::new();
            if !has_macro_attribute(tokens, name_index, |attribute| {
                !inert_lint_attribute(attribute)
            }) {
                for (literal, transcriber) in literal_macro_transcribers(file, group) {
                    arms.insert(literal, sites_in(file, transcriber));
                }
            }
            self.active.insert(
                name.clone(),
                LocalIncludeTemplate {
                    scope,
                    declaration: bang,
                    arms,
                },
            );
            self.undo.push((name, previous));
            return Vec::new();
        }
        let Some(name) = tokens[name_index].ident() else {
            return Vec::new();
        };
        let Some(template) = self.active.get(name) else {
            return Vec::new();
        };
        if template.declaration <= self.last_import
            || !is_direct_template_invocation(tokens, name_index)
            || macro_item_disabled(tokens, name_index)
        {
            return Vec::new();
        }
        let Some(literal) = file.macro_invocation_literal(&group) else {
            return Vec::new();
        };
        let Some(sites) = template.arms.get(&literal) else {
            return Vec::new();
        };
        let Some(first) = sites.first() else {
            return Vec::new();
        };
        let key = (template.declaration, scope, first.token());
        if self.seen.contains(&key) {
            return Vec::new();
        }
        let remaining = self.remaining.get_or_insert(4096);
        let Some(next) = remaining.checked_sub(sites.len()) else {
            self.overflow_at = Some(name_index);
            return Vec::new();
        };
        *remaining = next;
        self.seen.insert(key);
        sites
            .iter()
            .cloned()
            .map(|site| (template.scope, site))
            .collect()
    }
}

fn local_include_sites<'a>(
    file: &'a ScreenFile<'_>,
    range: Range<usize>,
) -> Vec<LocalMacroSite<'a>> {
    let tokens = &file.tokens;
    let mut result = Vec::new();
    let mut index = range.start;
    while index < range.end {
        if [
            "macro_rules",
            "use",
            "mod",
            "struct",
            "enum",
            "union",
            "type",
            "extern",
        ]
        .iter()
        .any(|keyword| tokens[index].is_keyword(keyword))
        {
            return Vec::new();
        }
        if let Some(end) = template_item_end(file, index, range.end) {
            index = end;
            continue;
        }
        if let Some(open) = opaque_group_open(tokens, index) {
            if tokens[index].is_punct('!') && tokens[index - 1].is_ident("include") {
                let name = index - 1;
                let mut work = AliasWork::Unlimited;
                let (start, absolute) =
                    path_start(tokens, name, &mut work).unwrap_or((name, false));
                let invocation = start.saturating_sub(usize::from(absolute) * 2);
                if !macro_item_disabled(tokens, invocation) {
                    result.push(LocalMacroSite::Reference(name));
                }
            }
            index = file.group_ends[open].unwrap_or(range.end).min(range.end);
        } else if tokens[index].is_punct('{')
            && !macro_item_disabled(tokens, index)
            && (index == range.start
                || tokens
                    .get(index.wrapping_sub(1))
                    .is_some_and(|token| matches!(token.kind, Tok::Punct('{' | '}' | ';'))))
        {
            index += 1;
        } else if matches!(tokens[index].kind, Tok::Punct('(' | '[' | '{')) {
            index = file.group_ends[index].unwrap_or(range.end).min(range.end);
        } else {
            index += 1;
        }
    }
    result
}

fn local_path_sites<'a>(
    file: &'a ScreenFile<'_>,
    range: Range<usize>,
    roots: &BTreeMap<String, DependencyRoot>,
) -> Vec<LocalMacroSite<'a>> {
    let tokens = &file.tokens;
    let mut result = Vec::new();
    let mut bindings = None;
    let mut index = range.start;
    while index < range.end {
        if tokens[index].is_keyword("let") && macro_item_disabled(tokens, index) {
            index += 1;
            while index < range.end && !tokens[index].is_punct(';') {
                index = file.group_ends[index].unwrap_or(index + 1).min(range.end);
            }
            index = (index + 1).min(range.end);
            continue;
        }
        if tokens[index].is_keyword("use") {
            let bindings = bindings
                .get_or_insert_with(|| local_macro_binding_sites(file, range.clone(), roots));
            let Some(&end) = bindings.harmless_uses.get(&index) else {
                return std::mem::take(&mut bindings.sites);
            };
            index = end;
            continue;
        }
        if [
            "macro_rules",
            "mod",
            "struct",
            "enum",
            "union",
            "type",
            "extern",
        ]
        .iter()
        .any(|keyword| tokens[index].is_keyword(keyword))
        {
            return bindings
                .unwrap_or_else(|| local_macro_binding_sites(file, range, roots))
                .sites;
        }
        if let Some(end) = template_item_end(file, index, range.end) {
            index = end;
        } else if let Some(open) = opaque_group_open(tokens, index).or_else(|| {
            (tokens[index].is_punct('{') && macro_item_disabled(tokens, index)).then_some(index)
        }) {
            index = file.group_ends[open].unwrap_or(range.end).min(range.end);
        } else if tokens[index]
            .ident()
            .is_some_and(|name| roots.get(name).is_some_and(|root| root.may_be_ratatui()))
            && is_path_separator(tokens, index + 1)
            && !is_path_separator(tokens, index.wrapping_sub(2))
        {
            result.push(LocalMacroSite::Reference(index));
            index += 1;
        } else {
            index += 1;
        }
    }
    if let Some(bindings) = bindings {
        result.extend(bindings.sites);
    }
    result
}

#[derive(Default)]
struct LocalMacroBindings<'a> {
    sites: Vec<LocalMacroSite<'a>>,
    harmless_uses: BTreeMap<usize, usize>,
}

fn local_macro_binding_sites<'a>(
    file: &'a ScreenFile<'_>,
    range: Range<usize>,
    roots: &BTreeMap<String, DependencyRoot>,
) -> LocalMacroBindings<'a> {
    let tokens = &file.tokens;
    let mut bindings = LocalMacroBindings::default();
    let mut index = range.start;
    while index < range.end {
        if tokens[index].is_keyword("use") {
            let (end, preserves_roots) =
                local_macro_use_sites(file, index, range.end, roots, &mut bindings.sites);
            if preserves_roots {
                bindings.harmless_uses.insert(index, end);
            }
            index = end;
            continue;
        }
        if let [external, krate, dependency, after, ..] = &tokens[index..range.end]
            && external.is_keyword("extern")
            && krate.is_keyword("crate")
            && let Some(root) = dependency.ident().and_then(|name| roots.get(name)).copied()
            && !macro_item_disabled(tokens, index)
        {
            let name = index + if after.is_keyword("as") { 4 } else { 2 };
            if name + 1 < range.end
                && let Some(visible) = tokens[name].ident()
                && visible != "_"
                && tokens[name + 1].is_punct(';')
                && matches!(
                    root.with_visible_name(visible),
                    DependencyRoot::Ratatui
                        | DependencyRoot::CanonicalAlias
                        | DependencyRoot::Mixed
                )
            {
                bindings.sites.push(LocalMacroSite::Extern(name));
            }
        }
        index = file.group_ends[index].unwrap_or(index + 1);
    }
    bindings
}

fn local_macro_use_sites<'a>(
    file: &'a ScreenFile<'_>,
    index: usize,
    limit: usize,
    roots: &BTreeMap<String, DependencyRoot>,
    sites: &mut Vec<LocalMacroSite<'a>>,
) -> (usize, bool) {
    let tokens = &file.tokens;
    let start = index + 1;
    let mut end = start;
    while end < limit && !tokens[end].is_punct(';') {
        end = file.group_ends[end].unwrap_or(end + 1);
    }
    if end >= limit {
        return (limit, false);
    }
    if macro_item_disabled(tokens, index) {
        return (end + 1, true);
    }
    if end - start > GENERATED_USE_TOKEN_LIMIT {
        sites.push(LocalMacroSite::WorkLimit(index));
        return (end + 1, false);
    }
    let mut position = start;
    let mut paths = Vec::new();
    path_tree_inner(
        &tokens[..=end],
        &mut position,
        &[],
        None,
        false,
        true,
        &mut paths,
    );
    let imports_preserved = !has_macro_attribute(tokens, index, |attribute| {
        !inert_lint_attribute(attribute) && !cfg_always_active(attribute)
    });
    let preserves_roots = position == end
        && imports_preserved
        && paths.iter().all(|leaf| {
            let name = match (leaf.rename, leaf.segments.as_slice()) {
                (Some((name, _)), _) => name,
                (None, [.., "*"]) => return false,
                (None, [.., name, "self"] | [.., name]) => *name,
                (None, []) => return true,
            };
            !roots.get(name).is_some_and(|root| root.may_be_ratatui())
        });
    if position == end {
        sites.extend(paths.into_iter().filter_map(|leaf| {
            let supported = match leaf.segments.as_slice() {
                ["crate" | "self" | "super", .., "Buffer"] => !leaf.absolute && imports_preserved,
                [_, "buffer", "Buffer"] => true,
                _ => false,
            };
            if !supported {
                return None;
            }
            let name = match leaf.rename {
                Some(("_", _)) => return None,
                Some(_) => leaf.terminal + 2,
                None => leaf.terminal,
            };
            Some(LocalMacroSite::BufferImport {
                path: ImportPath {
                    segments: leaf.segments,
                    absolute: leaf.absolute,
                },
                name,
            })
        }));
    }
    (end + 1, preserves_roots)
}

impl<'a> LocalMacroTemplates<'a> {
    fn enter_block(&mut self) {
        self.blocks.push((self.undo.len(), self.last_import));
    }

    fn leave_block(&mut self) {
        let Some((start, last_import)) = self.blocks.pop() else {
            return;
        };
        self.last_import = last_import;
        for (name, previous) in self.undo.drain(start..).rev() {
            if let Some(previous) = previous {
                self.active.insert(name, previous);
            } else {
                self.active.remove(name.as_ref());
            }
        }
    }

    fn observe_import(&mut self, token: usize) {
        self.last_import = token;
    }

    fn observe(
        &mut self,
        file: &'a ScreenFile<'_>,
        bang: usize,
        group: Range<usize>,
        receiver: Option<ImplReceiver>,
    ) -> Option<Range<usize>> {
        let tokens = &file.tokens;
        let invoked = bang.checked_sub(1)?;
        if !tokens[bang].is_punct('!') {
            return None;
        }
        if tokens[invoked].is_keyword("macro_rules") {
            if !macro_item_disabled(tokens, invoked) {
                self.define(file, invoked, group, receiver);
            }
            return None;
        }
        if self.active.is_empty() {
            return None;
        }
        let name = macro_identifier(tokens[invoked].ident()?);
        let template = self.active.get_mut(name.as_ref())?;
        let literal = file.macro_invocation_literal(&group)?;
        let transcriber = template.transcribers.get(&literal)?;
        if Some(template.receiver) == receiver
            && transcriber.start > self.last_import
            && is_direct_template_invocation(tokens, invoked)
        {
            template.transcribers.remove(&literal)
        } else {
            None
        }
    }

    fn define(
        &mut self,
        file: &'a ScreenFile<'_>,
        declaration: usize,
        definition: Range<usize>,
        receiver: Option<ImplReceiver>,
    ) {
        let tokens = &file.tokens;
        let Some(name) = tokens.get(declaration + 2).and_then(Token::ident) else {
            return;
        };
        let name = macro_identifier(name);
        let previous = self.active.remove(name.as_ref());
        let current = receiver
            .filter(|_| {
                !has_macro_attribute(tokens, declaration, |attribute| {
                    !inert_lint_attribute(attribute)
                })
            })
            .and_then(|receiver| {
                let transcribers = literal_macro_transcribers(file, definition);
                (!transcribers.is_empty()).then_some(LocalMacroTemplate {
                    receiver,
                    transcribers,
                })
            });
        let changed = current.is_some() || previous.is_some();
        if let Some(current) = current {
            self.active.insert(name.clone(), current);
        }
        if changed {
            self.undo.push((name, previous));
        }
    }
}

fn is_direct_template_invocation(tokens: &[Token], name: usize) -> bool {
    let mut start = name;
    while let Some((begin, attribute)) = invocation_attribute_before(tokens, start) {
        if !inert_lint_attribute(attribute) {
            return false;
        }
        start = begin;
    }
    tokens
        .get(start.wrapping_sub(1))
        .is_none_or(|token| matches!(token.kind, Tok::Punct('{' | '}' | ';')))
}

fn invocation_attribute_before(tokens: &[Token], end: usize) -> Option<(usize, &[Token])> {
    let close = end.checked_sub(1)?;
    if !tokens[close].is_punct(']') {
        return None;
    }
    let open = group_start(tokens, close, '[', ']')?;
    let before = open.checked_sub(1)?;
    let start = before.checked_sub(usize::from(tokens[before].is_punct('!')))?;
    tokens[start]
        .is_punct('#')
        .then_some((start, &tokens[open + 1..close]))
}

fn macro_arm_group_end(file: &ScreenFile<'_>, open: usize, limit: usize) -> Option<usize> {
    if !matches!(file.tokens.get(open)?.kind, Tok::Punct('(' | '[' | '{')) {
        return None;
    }
    file.group_ends[open].filter(|&end| end <= limit)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForwardedFragment {
    Other,
    Discarded,
    Meta,
    Pattern,
}

fn forwarded_fragment(file: &ScreenFile<'_>, definition: Range<usize>) -> ForwardedFragment {
    let Some((matcher, body)) = single_macro_arm(file, definition) else {
        return ForwardedFragment::Other;
    };
    let tokens = &file.tokens;
    if matches!(&tokens[matcher.clone()], [repeat, open, dollar, name, colon, kind, close, star]
        if repeat.is_punct('$') && open.is_punct('(') && dollar.is_punct('$')
            && name.ident().is_some() && colon.is_punct(':') && kind.is_ident("tt")
            && close.is_punct(')') && star.is_punct('*'))
        && matches!(&tokens[body.clone()], [output] if output.ident().is_some())
    {
        return ForwardedFragment::Discarded;
    }
    let [dollar, name, colon, kind] = &tokens[matcher] else {
        return ForwardedFragment::Other;
    };
    if !dollar.is_punct('$') || !colon.is_punct(':') {
        return ForwardedFragment::Other;
    }
    let (Some(name), Some(kind)) = (name.ident(), kind.ident()) else {
        return ForwardedFragment::Other;
    };
    match kind {
        "meta" => forwards_attribute(file, body, name).then_some(ForwardedFragment::Meta),
        "pat" | "pat_param" => {
            forwards_pattern(file, body, name).then_some(ForwardedFragment::Pattern)
        }
        _ => None,
    }
    .unwrap_or(ForwardedFragment::Other)
}

fn single_macro_arm(
    file: &ScreenFile<'_>,
    definition: Range<usize>,
) -> Option<(Range<usize>, Range<usize>)> {
    let tokens = &file.tokens;
    let matcher = definition.start + 1;
    let arrow = macro_arm_group_end(file, matcher, definition.end - 1)?;
    if !tokens.get(arrow).is_some_and(|token| token.is_punct('='))
        || !tokens
            .get(arrow + 1)
            .is_some_and(|token| token.is_punct('>'))
    {
        return None;
    }
    let open = arrow + 2;
    let end = macro_arm_group_end(file, open, definition.end - 1)?;
    let after = end
        + usize::from(
            tokens
                .get(end)
                .is_some_and(|token| token.is_punct(';') || token.is_punct(',')),
        );
    (after == definition.end - 1).then_some((matcher + 1..arrow - 1, open + 1..end - 1))
}

fn forwards_attribute(file: &ScreenFile<'_>, body: Range<usize>, name: &str) -> bool {
    let tokens = &file.tokens;
    let mut index = body.start;
    while index < body.end {
        if tokens[index].is_punct('#')
            && tokens
                .get(index + 1)
                .is_some_and(|token| token.is_punct('['))
            && tokens
                .get(index + 2)
                .is_some_and(|token| token.is_punct('$'))
            && tokens
                .get(index + 3)
                .is_some_and(|token| token.is_ident(name))
            && tokens
                .get(index + 4)
                .is_some_and(|token| token.is_punct(']'))
            && tokens
                .get(index + 5)
                .is_some_and(|token| token.is_keyword("fn"))
            && !macro_item_disabled(tokens, index + 5)
        {
            return true;
        }
        if let Some(group) = opaque_group_open(tokens, index) {
            index = file.group_ends[group].unwrap_or(body.end).min(body.end);
        } else {
            index += 1;
        }
    }
    false
}

fn forwards_pattern(file: &ScreenFile<'_>, body: Range<usize>, name: &str) -> bool {
    let tokens = &file.tokens;
    let mut index = body.start;
    while index + 1 < body.end {
        let disabled = disabled_export_end(file, index, index);
        if disabled > index {
            index = disabled;
            continue;
        }
        if let Some(group) = opaque_group_open(tokens, index) {
            index = file.group_ends[group].unwrap_or(body.end).min(body.end);
            continue;
        }
        if tokens[index].is_punct('$')
            && tokens[index + 1].is_ident(name)
            && !macro_item_disabled(tokens, index)
            && (index == body.start && index + 2 == body.end
                || index + 2 < body.end
                    && tokens[index + 2].is_punct('=')
                    && (index > body.start && tokens[index - 1].is_keyword("let")
                        || index + 3 < body.end && tokens[index + 3].is_punct('>')))
        {
            return true;
        }
        index += 1;
    }
    false
}

fn forwarded_drawing_meta(
    file: &ScreenFile<'_>,
    index: usize,
    limit: usize,
    dynamic: bool,
) -> bool {
    let tokens = &file.tokens;
    let open = index + 2;
    let Some(end) = macro_arm_group_end(file, open, limit) else {
        return false;
    };
    if dynamic
        && active_attribute_matches(file, open + 1..end - 1, true, |range, nested| {
            uncertain_lint_meta(file, range, true, nested)
        })
    {
        return true;
    }
    if !tokens.get(open + 1).is_some_and(is_silencing_attribute)
        || !tokens
            .get(open + 2)
            .is_some_and(|token| token.is_punct('('))
    {
        return false;
    }
    let Some(close) = macro_arm_group_end(file, open + 2, end - 1) else {
        return false;
    };
    if close != end - 1 {
        return false;
    }
    let mut at = open + 3;
    let mut start = true;
    while at < close - 1 {
        if start
            && at + 4 < close
            && tokens[at].is_ident("clippy")
            && is_path_separator(tokens, at + 1)
            && DRAWING_LINTS
                .iter()
                .any(|lint| tokens[at + 3].is_ident(lint))
            && (at + 4 == close - 1 || tokens[at + 4].is_punct(','))
        {
            return true;
        }
        if let Some(end) = macro_arm_group_end(file, at, close - 1) {
            at = end;
            start = false;
        } else {
            start = tokens[at].is_punct(',');
            at += 1;
        }
    }
    false
}

fn macro_transcribers(file: &ScreenFile<'_>, start: usize, end: usize) -> Vec<Range<usize>> {
    let tokens = &file.tokens;
    let mut pending = Vec::new();
    let mut matcher = start;
    while let Some(arrow) = macro_arm_group_end(file, matcher, end - 1) {
        if !tokens.get(arrow).is_some_and(|token| token.is_punct('='))
            || !tokens
                .get(arrow + 1)
                .is_some_and(|token| token.is_punct('>'))
        {
            break;
        }
        let open = arrow + 2;
        let Some(arm_end) = macro_arm_group_end(file, open, end - 1) else {
            break;
        };
        pending.push(open + 1..arm_end - 1);
        if !tokens
            .get(arm_end)
            .is_some_and(|token| token.is_punct(';') || token.is_punct(','))
        {
            break;
        }
        matcher = arm_end + 1;
    }
    pending
}

fn adjacent_punctuation(first: &Token, second: &Token) -> bool {
    first
        .punct_offset
        .zip(second.punct_offset)
        .is_some_and(|(a, b)| a + 1 == b)
}

fn repetition_end(file: &ScreenFile<'_>, open: usize, limit: usize) -> Option<usize> {
    let end = macro_arm_group_end(file, open, limit)?;
    let token = file.tokens.get(end).filter(|_| end < limit)?;
    if matches!(token.kind, Tok::Punct('(' | ')' | '[' | ']' | '{' | '}')) {
        return None;
    }
    let mut operator = end + 1;
    if operator < limit && adjacent_punctuation(token, &file.tokens[operator]) {
        let pair = match (&token.kind, &file.tokens[operator].kind) {
            (Tok::Punct(a), Tok::Punct(b)) => Some((*a, *b)),
            _ => None,
        };
        if matches!(
            pair,
            Some(
                ('=' | '-' | '>', '>')
                    | ('<', '-' | '=' | '<')
                    | (':', ':')
                    | ('.', '.')
                    | (
                        '=' | '!' | '>' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^',
                        '='
                    )
                    | ('&', '&')
                    | ('|', '|')
            )
        ) {
            let second = operator;
            operator += 1;
            if matches!(pair, Some(('.', '.') | ('<', '<') | ('>', '>')))
                && operator < limit
                && adjacent_punctuation(&file.tokens[second], &file.tokens[operator])
                && (file.tokens[operator].is_punct('=')
                    || pair == Some(('.', '.')) && file.tokens[operator].is_punct('.'))
            {
                operator += 1;
            }
        }
    }
    if operator == end + 1 && (token.is_punct('*') || token.is_punct('+') || token.is_punct('?')) {
        return Some(end);
    }
    file.tokens
        .get(operator)
        .filter(|token| operator < limit && (token.is_punct('*') || token.is_punct('+')))
        .map(|_| operator)
}

fn uncertain_macro_lint(
    file: &ScreenFile<'_>,
    index: usize,
    limit: usize,
    dual_eligible: bool,
    substituted_wrapper: bool,
) -> bool {
    let tokens = &file.tokens;
    if !tokens[index].is_punct('#') {
        return false;
    }
    let open = index + 1 + usize::from(tokens.get(index + 1).is_some_and(|t| t.is_punct('!')));
    if !tokens.get(open).is_some_and(|t| t.is_punct('[')) {
        return false;
    }
    let Some(end) = macro_arm_group_end(file, open, limit) else {
        return false;
    };
    active_attribute_matches(
        file,
        open + 1..end - 1,
        substituted_wrapper,
        |range, nested| uncertain_lint_meta(file, range, dual_eligible, nested),
    )
}

fn exported_macro(file: &ScreenFile<'_>, declaration: usize) -> bool {
    let tokens = &file.tokens;
    let mut boundary = before_visibility(tokens, declaration);
    while let Some(attribute) = outer_attribute_before(tokens, boundary) {
        if active_attribute_matches(
            file,
            attribute.start + 2..attribute.end - 1,
            false,
            |range, _| {
                tokens
                    .get(range.start)
                    .is_some_and(|token| token.is_ident("macro_export"))
            },
        ) {
            return true;
        }
        boundary = attribute.start;
    }
    false
}

fn record_macro_declaration<'a>(
    file: &'a ScreenFile<'_>,
    scope: &mut TypeScope<'a>,
    index: usize,
    group: Range<usize>,
    active: bool,
) -> Vec<Range<usize>> {
    let tokens = &file.tokens;
    if !tokens[index].is_punct('!')
        || !tokens[index - 1].is_keyword("macro_rules")
        || macro_item_disabled(tokens, index - 1)
    {
        return Vec::new();
    }
    let Some(name) = tokens.get(index + 1).and_then(Token::ident) else {
        return Vec::new();
    };
    scope.record_textual_macro(tokens, name, index);
    scope.record_macro_forwarder(file, name, index, group.start, group.end);
    if active && exported_macro(file, index - 1) {
        return macro_transcribers(file, group.start + 1, group.end);
    }
    Vec::new()
}

fn active_attribute_matches(
    file: &ScreenFile<'_>,
    range: Range<usize>,
    substituted_wrapper: bool,
    matches_meta: impl Fn(Range<usize>, bool) -> bool,
) -> bool {
    let tokens = &file.tokens;
    let mut pending = vec![(range, false)];
    while let Some((range, nested)) = pending.pop() {
        let literal = tokens
            .get(range.start)
            .is_some_and(|token| token.is_ident("cfg_attr"));
        let substituted = substituted_wrapper
            && matches!(&tokens[range.clone()], [dollar, name, ..]
                if dollar.is_punct('$') && name.ident().is_some_and(|name| name != "crate"));
        let open = range.start + 1 + usize::from(substituted);
        if (literal || substituted)
            && tokens.get(open).is_some_and(|token| token.is_punct('('))
            && let Some(end) = macro_arm_group_end(file, open, range.end)
        {
            if substituted && matches_meta(range.clone(), nested) {
                return true;
            }
            let predicate = open + 1;
            let mut comma = predicate;
            while comma < end - 1 && !tokens[comma].is_punct(',') {
                comma = macro_arm_group_end(file, comma, end - 1).unwrap_or(comma + 1);
            }
            let disabled = comma == predicate + 3
                && tokens[predicate].is_ident("any")
                && tokens[predicate + 1].is_punct('(')
                && tokens[predicate + 2].is_punct(')');
            if disabled || comma >= end - 1 {
                continue;
            }
            let mut start = comma + 1;
            let mut cursor = start;
            while cursor < end - 1 {
                if tokens[cursor].is_punct(',') {
                    pending.push((start..cursor, true));
                    start = cursor + 1;
                    cursor += 1;
                } else {
                    cursor = macro_arm_group_end(file, cursor, end - 1).unwrap_or(cursor + 1);
                }
            }
            pending.push((start..end - 1, true));
        } else if matches_meta(range, nested) {
            return true;
        }
    }
    false
}

fn uncertain_lint_meta(
    file: &ScreenFile<'_>,
    range: Range<usize>,
    dual_eligible: bool,
    nested: bool,
) -> bool {
    let tokens = &file.tokens;
    let open = range.start;
    let limit = range.end;
    let simple_level = tokens.get(open).is_some_and(|t| t.is_punct('$'))
        && tokens.get(open + 1).is_some_and(|t| t.ident().is_some());
    let repeated_level = if dual_eligible
        && tokens.get(open).is_some_and(|t| t.is_punct('$'))
        && tokens.get(open + 1).is_some_and(|t| t.is_punct('('))
    {
        repetition_end(file, open + 1, limit)
    } else {
        None
    };
    let dynamic_level = simple_level || repeated_level.is_some();
    let level_open = if let Some(end) = repeated_level {
        end + 1
    } else if simple_level {
        open + 2
    } else if tokens.get(open).is_some_and(is_silencing_attribute) {
        open + 1
    } else {
        return false;
    };
    if !tokens.get(level_open).is_some_and(|t| t.is_punct('(')) {
        return false;
    }
    let Some(end) = macro_arm_group_end(file, level_open, limit) else {
        return false;
    };
    let mut position = level_open + 1;
    let mut start = true;
    while position < end - 1 {
        let repeated_tool = if dual_eligible
            && tokens[position].is_punct('$')
            && tokens
                .get(position + 1)
                .is_some_and(|token| token.is_punct('('))
        {
            repetition_end(file, position + 1, end - 1)
        } else {
            None
        };
        let simple_tool = tokens[position].is_punct('$')
            && tokens
                .get(position + 1)
                .and_then(Token::ident)
                .is_some_and(|name| name != "crate");
        let dynamic_tool = simple_tool || repeated_tool.is_some();
        let tool_end = repeated_tool.map_or(position + 1 + usize::from(simple_tool), |end| end + 1);
        let whole_repetition = repeated_tool.is_some()
            && matches!(tokens.get(position + 2..position + 5), Some([dollar, name, close])
                if dollar.is_punct('$') && name.ident().is_some_and(|name| name != "crate")
                    && close.is_punct(')'));
        if start
            && dual_eligible
            && (simple_tool || whole_repetition)
            && (tool_end == end - 1
                || tokens
                    .get(tool_end)
                    .is_some_and(|token| token.is_punct(',')))
        {
            return true;
        }
        if start
            && tool_end + 3 < end
            && (tokens[position].is_ident("clippy") || dynamic_tool)
            && is_path_separator(tokens, tool_end)
        {
            let leaf = tool_end + 2;
            let repeated_target = if dual_eligible
                && tokens[leaf].is_punct('$')
                && tokens
                    .get(leaf + 1)
                    .is_some_and(|token| token.is_punct('('))
            {
                repetition_end(file, leaf + 1, end - 1)
            } else {
                None
            };
            let simple_target = tokens[leaf].is_punct('$')
                && tokens
                    .get(leaf + 1)
                    .is_some_and(|token| token.ident().is_some());
            let dynamic_target = simple_target || repeated_target.is_some();
            let literal_target = DRAWING_LINTS.iter().any(|lint| tokens[leaf].is_ident(lint));
            let after =
                repeated_target.map_or(leaf + 1 + usize::from(simple_target), |end| end + 1);
            if (dynamic_target && (!dynamic_tool || dual_eligible)
                || (dynamic_level || dynamic_tool) && literal_target)
                && (!nested
                    || dynamic_level
                    || simple_target && !dynamic_tool
                    || dual_eligible && dynamic_target)
                && (after == end - 1 || tokens.get(after).is_some_and(|token| token.is_punct(',')))
            {
                return true;
            }
        }
        if let Some(group_end) = macro_arm_group_end(file, position, end - 1) {
            position = group_end;
            start = false;
        } else {
            start = tokens[position].is_punct(',');
            position += 1;
        }
    }
    false
}

fn macro_lint_level_violations(source: usize, types: &TypeScopes<'_>) -> Vec<(usize, Violation)> {
    let file = &types.files[source];
    let tokens = &file.tokens;
    let active = types.sources[source].export_activity == ExportActivity::Active;
    let mut pending = vec![(0..tokens.len(), false, false, active)];
    let mut violations = Vec::new();
    while let Some((range, transcriber, inherited_opaque, inherited_active)) = pending.pop() {
        let mut index = range.start;
        let mut opaque_end = range.start;
        let mut disabled_end = range.start;
        while index < range.end {
            disabled_end = disabled_export_end(file, index, disabled_end);
            let active = inherited_active && index >= disabled_end;
            let opaque = inherited_opaque || index < opaque_end;
            if tokens[index].is_ident("macro_rules")
                && tokens
                    .get(index + 1)
                    .is_some_and(|token| token.is_punct('!'))
                && tokens
                    .get(index + 2)
                    .is_some_and(|token| token.ident().is_some())
                && let Some(end) = macro_arm_group_end(file, index + 3, range.end)
            {
                if !macro_item_disabled(tokens, index) {
                    pending.extend(
                        macro_transcribers(file, index + 4, end)
                            .into_iter()
                            .map(|range| (range, true, opaque, active)),
                    );
                }
                index = end;
                continue;
            }
            if let Some(end) = types.proven_stringify_end(source, index, range.end) {
                index = end;
                continue;
            }
            if transcriber
                && uncertain_macro_lint(
                    file,
                    index,
                    range.end,
                    !opaque,
                    active && !opaque && !macro_item_disabled(tokens, index),
                )
            {
                violations.push((
                    index,
                    Violation::at_line(
                        CiStep::Screen,
                        file.path,
                        tokens[index].line,
                        "C1: macro-generated drawing lint level cannot be proven safe",
                    ),
                ));
            }
            if transcriber
                && !is_path_separator(tokens, index.wrapping_sub(2))
                && let Some(name) = tokens[index].ident()
                && tokens
                    .get(index + 1)
                    .is_some_and(|token| token.is_punct('!'))
                && let Some(position) = types.sources[source].enclosing[index]
            {
                let scope = match position {
                    ScopePosition::Rust(scope)
                    | ScopePosition::Opaque(scope)
                    | ScopePosition::MatchesPattern(scope, _, _) => scope,
                };
                let fragment = types.forwarded_fragment_at(scope, index, name);
                let dynamic = fragment == Some(ForwardedFragment::Meta)
                    && active
                    && !opaque
                    && !macro_item_disabled(tokens, index);
                if matches!(fragment, Some(ForwardedFragment::Meta) | None)
                    && forwarded_drawing_meta(file, index, range.end, dynamic)
                {
                    violations.push((
                        index,
                        Violation::at_line(
                            CiStep::Screen,
                            file.path,
                            tokens[index].line,
                            "C1: forwarded drawing lint metadata is uncertain",
                        ),
                    ));
                }
            }
            if transcriber
                && !inherited_opaque
                && index >= opaque_end
                && index >= 4
                && tokens[index - 4].is_punct('$')
                && tokens[index - 3]
                    .ident()
                    .is_some_and(|name| name != "crate")
                && is_path_separator(tokens, index - 2)
                && tokens[index].ident().is_some()
                && tokens
                    .get(index + 1)
                    .is_some_and(|token| token.is_punct('!'))
                && forwarded_drawing_meta(file, index, range.end, false)
            {
                violations.push((
                    index,
                    Violation::at_line(
                        CiStep::Screen,
                        file.path,
                        tokens[index].line,
                        "C1: forwarded drawing lint metadata is uncertain",
                    ),
                ));
            }
            if tokens[index].ident().is_some()
                && tokens
                    .get(index + 1)
                    .is_some_and(|token| token.is_punct('!'))
                && let Some(end) = macro_arm_group_end(file, index + 2, range.end)
            {
                opaque_end = opaque_end.max(end);
            }
            index += 1;
        }
    }
    violations
}

fn include_violations(source: usize, types: &TypeScopes<'_>) -> Vec<(usize, Violation)> {
    let file = &types.files[source];
    let mut violations = Vec::new();
    for (index, token) in file.tokens.iter().enumerate() {
        if token.ident().is_none() {
            continue;
        }
        if !file
            .tokens
            .get(index + 1)
            .is_some_and(|token| token.is_punct('!'))
            || macro_arm_group_end(file, index + 2, file.tokens.len()).is_none()
        {
            continue;
        }
        let mut work = AliasWork::Unlimited;
        let Ok(Some(scope)) = types.proven_field_pattern_scope(source, index, &mut work) else {
            continue;
        };
        let visible =
            include_site_visible(file, types, index, scope, index, &mut work).unwrap_or(false);
        let (start, absolute) =
            path_start(&file.tokens, index, &mut work).unwrap_or((index, false));
        let invocation = start.saturating_sub(usize::from(absolute) * 2);
        if visible && !macro_item_disabled(&file.tokens, invocation) {
            violations.push((
                index,
                Violation::at_line(
                    CiStep::Screen,
                    file.path,
                    token.line,
                    "C1: include! source coverage is uncertain at this site",
                ),
            ));
        }
    }
    let mut reported = BTreeSet::new();
    for &(site, definition_scope, invocation_scope, invocation) in &types.reached_includes[source] {
        let mut work = AliasWork::Limited(4096);
        let visible = include_site_visible(file, types, site, definition_scope, site, &mut work)
            .and_then(|visible| {
                if visible {
                    include_site_visible(file, types, site, invocation_scope, invocation, &mut work)
                } else {
                    Ok(false)
                }
            });
        if visible.unwrap_or(true) && reported.insert(site) {
            violations.push((
                site,
                Violation::at_line(
                    CiStep::Screen,
                    file.path,
                    file.tokens[site].line,
                    "C1: include! source coverage is uncertain at this site",
                ),
            ));
        }
    }
    violations
}

fn include_site_visible(
    file: &ScreenFile<'_>,
    types: &TypeScopes<'_>,
    index: usize,
    scope: usize,
    cutoff: usize,
    work: &mut AliasWork,
) -> Result<bool, AliasResolutionError> {
    let Some(name) = file.tokens[index].ident() else {
        return Ok(false);
    };
    if !is_path_separator(&file.tokens, index.wrapping_sub(2)) {
        return types.include_name_visible(scope, cutoff, name, work);
    }
    let (start, absolute) = path_start(&file.tokens, index, work)?;
    if absolute && !expression_path_boundary(file.tokens.get(start.wrapping_sub(3))) {
        return Ok(false);
    }
    if name == "include" && index == start + 3 {
        let Some(root_name) = file.tokens[start].ident() else {
            return Ok(false);
        };
        let visible = if let Some(root) = StandardMacroRoot::from_name(root_name) {
            if absolute {
                types.matches_absolute_root_visible(scope, root, work)
            } else {
                types.matches_standard_root_visible(scope, root, work)
            }
        } else {
            types.matches_aliased_root_visible(scope, root_name, absolute, work)
        }?;
        if visible {
            return Ok(true);
        }
    }
    if absolute {
        Ok(false)
    } else {
        types.standard_local_qualified_bounded(
            scope,
            start,
            index,
            MacroLookup::QualifiedInclude,
            work,
        )
    }
}

fn literal_macro_transcribers<'a>(
    file: &'a ScreenFile<'_>,
    definition: Range<usize>,
) -> BTreeMap<MacroLiteral<'a>, Range<usize>> {
    let tokens = &file.tokens;
    let limit = definition.end - 1;
    let mut matcher = definition.start + 1;
    let mut transcribers = BTreeMap::new();
    while let Some(arrow) = macro_arm_group_end(file, matcher, limit) {
        let Some(literal) = macro_literal(&tokens[matcher + 1..arrow - 1]) else {
            break;
        };
        if !tokens[arrow].is_punct('=')
            || !tokens
                .get(arrow + 1)
                .is_some_and(|token| token.is_punct('>'))
        {
            break;
        }
        let open = arrow + 2;
        let Some(end) = macro_arm_group_end(file, open, limit) else {
            break;
        };
        transcribers.entry(literal).or_insert(open + 1..end - 1);
        if !tokens[end].is_punct(';') {
            break;
        }
        matcher = end + 1;
    }
    transcribers
}

fn mark_local_macro_arm(
    file: &ScreenFile<'_>,
    transcriber: Range<usize>,
    scope: usize,
    enclosing: &mut [Option<ScopePosition>],
) {
    let tokens = &file.tokens;
    let mut index = transcriber.start;
    while index < transcriber.end {
        if let Some(open) = opaque_group_open(tokens, index) {
            index = file.group_ends[open].unwrap_or(transcriber.end);
            continue;
        }
        if let Some(end) = matches_angle_end(file, index, transcriber.end) {
            index = end;
            continue;
        }
        if let Some(end) = template_item_end(file, index, transcriber.end) {
            index = end;
            continue;
        }
        if tokens[index].is_keyword("Self")
            && is_template_field_pattern(file, index, transcriber.end)
        {
            enclosing[index] = Some(ScopePosition::Rust(scope));
        }
        index += 1;
    }
}

fn template_item_end(file: &ScreenFile<'_>, index: usize, limit: usize) -> Option<usize> {
    if !["fn", "impl", "mod", "trait"]
        .iter()
        .any(|keyword| file.tokens[index].is_keyword(keyword))
    {
        return None;
    }
    let body = file.header_bodies[index + 1]?;
    file.group_ends[body].filter(|&end| end <= limit)
}

fn starts_binding_item(tokens: &[Token], index: usize) -> bool {
    let mut start = before_visibility(tokens, index);
    while let Some(attribute) = outer_attribute_before(tokens, start) {
        start = attribute.start;
    }
    let Some(previous) = start.checked_sub(1) else {
        return true;
    };
    match tokens[previous].kind {
        Tok::Punct('{' | '}' | ';') => true,
        Tok::Punct(']') => group_start(tokens, previous, '[', ']').is_some_and(|open| {
            open >= 2 && tokens[open - 2].is_punct('#') && tokens[open - 1].is_punct('!')
        }),
        _ => false,
    }
}

fn semicolon_bounded_binding(tokens: &[Token], index: usize) -> bool {
    let token = &tokens[index];
    if token.is_keyword("let") {
        return true;
    }
    let is_static = token.is_keyword("static");
    if !is_static && !token.is_keyword("const") {
        return false;
    }
    let next = index + 1;
    let name = next
        + usize::from(
            is_static
                && tokens
                    .get(next)
                    .is_some_and(|token| token.is_keyword("mut")),
        );
    tokens.get(name).and_then(Token::ident).is_some()
        && tokens
            .get(name + 1)
            .is_some_and(|token| token.is_punct(':'))
        && starts_binding_item(tokens, index)
}

fn disabled_export_end(file: &ScreenFile<'_>, index: usize, previous: usize) -> usize {
    if index < previous {
        return previous;
    }
    let tokens = &file.tokens;
    if semicolon_bounded_binding(tokens, index) && macro_item_disabled(tokens, index) {
        let mut end = index + 1;
        while let Some(token) = tokens.get(end) {
            match token.kind {
                Tok::Punct(';') => return end + 1,
                Tok::Punct('}' | ')' | ']') => break,
                Tok::Punct('{' | '(' | '[') => {
                    let Some(next) = file.group_ends[end] else {
                        break;
                    };
                    end = next;
                }
                _ => end += 1,
            }
        }
        return previous;
    }
    let end = if tokens[index].is_punct('{') {
        file.group_ends[index]
    } else {
        template_item_end(file, index, tokens.len())
    };
    if let Some(end) = end
        && let Some(anchor) = executable_item_anchor(tokens, index)
        && macro_item_disabled(tokens, anchor)
    {
        return end;
    }
    previous
}

fn is_template_field_pattern(file: &ScreenFile<'_>, index: usize, limit: usize) -> bool {
    let tokens = &file.tokens;
    if !tokens.get(index + 1).is_some_and(|open| open.is_punct('{')) {
        return false;
    }
    if tokens[index - 1].is_keyword("let") {
        return true;
    }
    let Some(end) = file.group_ends[index + 1].filter(|&end| end < limit) else {
        return false;
    };
    tokens[end].is_keyword("in")
        || tokens[end].is_punct('=') && tokens.get(end + 1).is_some_and(|next| next.is_punct('>'))
}

#[derive(Clone, Copy)]
enum SelfReceiver {
    Inherit,
    Mask,
    Concrete(ImplReceiver),
}

impl SelfReceiver {
    fn resolve(self, parent: Option<ImplReceiver>) -> Option<ImplReceiver> {
        match self {
            Self::Inherit => parent,
            Self::Mask => None,
            Self::Concrete(target) => Some(target),
        }
    }
}

fn self_receiver_scopes(file: &ScreenFile<'_>) -> Vec<SelfReceiver> {
    let tokens = &file.tokens;
    let mut scopes = vec![SelfReceiver::Inherit; tokens.len()];
    let mut index = 0;
    while index < tokens.len() {
        if let Some(open) = opaque_group_open(tokens, index) {
            index = file.group_ends[open].unwrap_or(tokens.len());
            continue;
        }
        if let Some((body, receiver)) = self_receiver_body(file, index, tokens.len()) {
            scopes[body] = receiver;
            index = body;
        }
        index += 1;
    }
    scopes
}

fn self_receiver_body(
    file: &ScreenFile<'_>,
    index: usize,
    limit: usize,
) -> Option<(usize, SelfReceiver)> {
    let tokens = &file.tokens;
    let is_impl = tokens[index].is_ident("impl") && starts_impl_item(tokens, index);
    let is_trait =
        tokens[index].is_ident("trait") && tokens.get(index + 1).and_then(Token::ident).is_some();
    if !is_impl && !is_trait {
        return None;
    }
    let body = file.header_bodies[index + 1].filter(|&body| body < limit)?;
    let receiver = if is_impl {
        concrete_impl_receiver(file, index, body).map_or(SelfReceiver::Mask, SelfReceiver::Concrete)
    } else {
        SelfReceiver::Mask
    };
    Some((body, receiver))
}

fn record_item_receiver(
    file: &ScreenFile<'_>,
    index: usize,
    limit: usize,
    in_impl: bool,
    receivers: &mut BTreeMap<usize, SelfReceiver>,
    impl_bodies: &mut BTreeSet<usize>,
) -> bool {
    let token = &file.tokens[index];
    if token.is_keyword("impl") || token.is_keyword("trait") {
        let Some((body, receiver)) = self_receiver_body(file, index, limit) else {
            return false;
        };
        receivers.insert(body, receiver);
        if token.is_keyword("impl") {
            impl_bodies.insert(body);
        }
    } else if token.is_keyword("fn")
        && let Some(body) = file.header_bodies[index + 1]
    {
        receivers.insert(
            body,
            if in_impl {
                SelfReceiver::Inherit
            } else {
                SelfReceiver::Mask
            },
        );
    }
    true
}

fn executable_item_anchor(tokens: &[Token], index: usize) -> Option<usize> {
    if tokens[index].is_keyword("impl") {
        return Some(
            index
                - usize::from(
                    tokens
                        .get(index.wrapping_sub(1))
                        .is_some_and(|t| t.is_keyword("unsafe")),
                ),
        );
    }
    if !tokens[index].is_keyword("fn") {
        return Some(index);
    }
    let mut start = index;
    let mut count = 0;
    loop {
        let previous = tokens.get(start.wrapping_sub(1));
        let abi = previous.is_some_and(|token| token.string().is_some())
            && tokens
                .get(start.wrapping_sub(2))
                .is_some_and(|token| token.is_keyword("extern"));
        let qualifier = previous.is_some_and(|token| {
            ["const", "async", "unsafe", "extern"]
                .iter()
                .any(|keyword| token.is_keyword(keyword))
        });
        if !abi && !qualifier {
            break;
        }
        if count == 4 {
            return None;
        }
        start -= if abi { 2 } else { 1 };
        count += 1;
    }
    if tokens
        .get(start.wrapping_sub(1))
        .is_some_and(|token| token.is_keyword("default") || token.is_keyword("safe"))
    {
        return None;
    }
    Some(start)
}

fn inline_function_attribute(attribute: &[Token]) -> bool {
    match attribute {
        [name] => name.is_keyword("inline"),
        [name, open, mode, close] => {
            name.is_keyword("inline")
                && open.is_punct('(')
                && (mode.is_keyword("always") || mode.is_keyword("never"))
                && close.is_punct(')')
        }
        _ => false,
    }
}

fn starts_impl_item(tokens: &[Token], index: usize) -> bool {
    let start = index
        - usize::from(
            tokens
                .get(index.wrapping_sub(1))
                .is_some_and(|token| token.is_ident("unsafe")),
        );
    tokens
        .get(start.wrapping_sub(1))
        .is_none_or(|token| matches!(token.kind, Tok::Punct('{' | '}' | ';' | ']')))
}

fn concrete_impl_receiver(
    file: &ScreenFile<'_>,
    declaration: usize,
    body: usize,
) -> Option<ImplReceiver> {
    let tokens = &file.tokens;
    let ends = &file.group_ends;
    let generic_start = declaration + 1;
    let trait_start = if tokens.get(generic_start)?.is_punct('<') {
        ends[generic_start]?
    } else {
        generic_start
    };
    let (_, separator) = impl_path(&tokens[..body], ends, trait_start, true)?;
    if !tokens.get(separator)?.is_ident("for") {
        return None;
    }
    let receiver_start = separator + 1;
    let (receiver, boundary, bare) = impl_receiver_path(&tokens[..body], ends, receiver_start)?;
    if boundary != body && !tokens.get(boundary)?.is_ident("where") {
        return None;
    }
    if bare && trait_start != generic_start {
        let (parameters, _) = generic_slots(&tokens[..trait_start], generic_start)?;
        let name = tokens[receiver.ident].ident()?;
        if parameters.iter().any(|range| {
            impl_type_parameter(tokens, ends, range).is_some_and(|parameter| parameter == name)
        }) {
            return None;
        }
    }
    Some(receiver)
}

fn impl_receiver_path(
    tokens: &[Token],
    ends: &[Option<usize>],
    start: usize,
) -> Option<(ImplReceiver, usize, bool)> {
    if !tokens.get(start)?.is_punct('(') {
        let (receiver, end) = impl_receiver_type(tokens, ends, start)?;
        return Some((receiver, end, receiver.ident == start));
    }
    let boundary = ends[start]?;
    if boundary > tokens.len() {
        return None;
    }
    let mut inner = start;
    let mut end = boundary;
    while inner < end && tokens[inner].is_punct('(') && ends[inner] == Some(end) {
        inner += 1;
        end -= 1;
    }
    let (receiver, inner_end) = impl_receiver_type(&tokens[..end], ends, inner)?;
    (inner_end == end).then_some((receiver, boundary, receiver.ident == inner))
}

fn impl_receiver_type(
    tokens: &[Token],
    ends: &[Option<usize>],
    start: usize,
) -> Option<(ImplReceiver, usize)> {
    let (ident, end) = impl_path(tokens, ends, start, false)?;
    let angle = end + 2 * usize::from(is_path_separator(tokens, end));
    let arguments = tokens
        .get(angle)
        .filter(|token| token.is_punct('<'))
        .map(|_| angle);
    let boundary = arguments.map_or(Some(end), |open| ends[open])?;
    let arguments = arguments.filter(|&open| {
        ends[open] != Some(open + 2)
            || !tokens
                .get(open + 1)
                .is_some_and(|token| token.is_punct('>'))
    });
    (boundary <= tokens.len()).then_some((ImplReceiver { ident, arguments }, boundary))
}

fn impl_path(
    tokens: &[Token],
    ends: &[Option<usize>],
    start: usize,
    type_arguments: bool,
) -> Option<(usize, usize)> {
    let mut position = start + 2 * usize::from(is_path_separator(tokens, start));
    loop {
        tokens.get(position)?.ident()?;
        let ident = position;
        position += 1;
        if type_arguments
            && tokens
                .get(position)
                .is_some_and(|token| token.is_punct('<'))
        {
            position = ends[position]?;
        }
        if !is_path_separator(tokens, position)
            || tokens.get(position + 2).and_then(Token::ident).is_none()
        {
            return Some((ident, position));
        }
        position += 2;
    }
}

fn impl_type_parameter<'a>(
    tokens: &'a [Token],
    ends: &[Option<usize>],
    range: &Range<usize>,
) -> Option<&'a str> {
    let mut position = range.start;
    while position < range.end && tokens[position].is_punct('#') {
        position = ends.get(position + 1).copied().flatten()?;
    }
    if position >= range.end || tokens[position].is_ident("const") {
        return None;
    }
    tokens[position].ident()
}

#[derive(Default)]
enum ModuleFile {
    #[default]
    Missing,
    Unique(usize),
    Ambiguous,
}

#[derive(Default)]
struct ModuleDirectory<'a> {
    children: BTreeMap<&'a str, usize>,
    file: ModuleFile,
    path: PathBuf,
}

struct ModulePaths<'a> {
    directories: Vec<ModuleDirectory<'a>>,
    exact: BTreeMap<&'a Path, usize>,
}

impl<'a> ModulePaths<'a> {
    fn include(&mut self, file: &'a Path, source: usize) -> Option<usize> {
        self.exact.insert(file, source);
        let relative = file.strip_prefix(SCREEN_SOURCE).ok()?;
        let mut directory = 0;
        for part in relative.parent()? {
            directory = self.include_child(directory, part.to_str()?);
        }
        if file == Path::new(SCREEN_LIB) {
            return Some(directory);
        }
        let direct = self.include_child(directory, relative.file_stem()?.to_str()?);
        self.claim(direct, source);
        if relative.file_name()?.to_str()? == "mod.rs" {
            self.claim(directory, source);
            Some(directory)
        } else {
            Some(direct)
        }
    }

    fn claim(&mut self, directory: usize, source: usize) {
        let candidate = &mut self.directories[directory].file;
        *candidate = match candidate {
            ModuleFile::Missing => ModuleFile::Unique(source),
            _ => ModuleFile::Ambiguous,
        };
    }

    fn include_child(&mut self, directory: usize, name: &'a str) -> usize {
        if let Some(child) = self.child(directory, name) {
            return child;
        }
        let child = self.directories.len();
        self.directories.push(ModuleDirectory {
            path: self.directories[directory].path.join(name),
            ..ModuleDirectory::default()
        });
        self.directories[directory].children.insert(name, child);
        child
    }

    fn child(&self, directory: usize, name: &str) -> Option<usize> {
        self.directories[directory].children.get(name).copied()
    }

    fn parent_directory(&self, path: &Path) -> Option<usize> {
        let mut directory = 0;
        for part in path.strip_prefix(SCREEN_SOURCE).ok()?.parent()? {
            directory = self.child(directory, part.to_str()?)?;
        }
        Some(directory)
    }

    fn file(&self, directory: usize, name: &str) -> Option<FileModule> {
        let directory = self.child(directory, name)?;
        match self.directories[directory].file {
            ModuleFile::Unique(source) => Some(FileModule {
                source,
                directory,
                matches_textual: false,
                declaration: 0,
                explicit: false,
            }),
            ModuleFile::Missing | ModuleFile::Ambiguous => None,
        }
    }

    fn explicit_path(base: &Path, value: &str) -> Option<PathBuf> {
        if value.contains('\\') {
            return None;
        }
        let mut path = base.to_path_buf();
        for component in Path::new(value).components() {
            match component {
                Component::Normal(part) => path.push(part),
                Component::CurDir => {}
                _ => return None,
            }
        }
        path.starts_with(SCREEN_SOURCE).then_some(path)
    }

    fn explicit_file(&self, base: &Path, value: &str) -> Option<FileModule> {
        let path = Self::explicit_path(base, value)?;
        Some(FileModule {
            source: *self.exact.get(path.as_path())?,
            directory: self.parent_directory(&path)?,
            matches_textual: false,
            declaration: 0,
            explicit: true,
        })
    }

    fn parent_file_candidate(base: &Path, value: &str) -> bool {
        if value.contains('\\') || !base.starts_with(SCREEN_SOURCE) {
            return false;
        }
        let mut path = base.to_path_buf();
        let mut parent = false;
        for component in Path::new(value).components() {
            match component {
                Component::Normal(part) => path.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    if path == Path::new(SCREEN_SOURCE) || !path.pop() {
                        return false;
                    }
                    parent = true;
                }
                _ => return false,
            }
        }
        parent
    }

    fn explicit_directory(&self, base: &Path, value: &str) -> Option<usize> {
        let path = Self::explicit_path(base, value)?;
        let mut directory = 0;
        for component in path.strip_prefix(SCREEN_SOURCE).ok()? {
            directory = self.child(directory, component.to_str()?)?;
        }
        Some(directory)
    }
}

#[derive(Default)]
struct FileMacroTracking<'a> {
    enclosing: Vec<Option<ScopePosition>>,
    exported_transcribers: Vec<Range<usize>>,
    local_macros: LocalMacroTemplates<'a>,
    local_includes: LocalIncludeTemplates<'a>,
    local_paths: LocalIncludeTemplates<'a>,
}

impl FileMacroTracking<'_> {
    fn enter_block(&mut self) {
        self.local_macros.enter_block();
        self.local_includes.enter_block();
        self.local_paths.enter_block();
    }

    fn leave_block(&mut self) {
        self.local_macros.leave_block();
        self.local_includes.leave_block();
        self.local_paths.leave_block();
    }

    fn observe_import(&mut self, index: usize) {
        self.local_macros.observe_import(index);
        self.local_includes.observe_import(index);
        self.local_paths.observe_import(index);
    }
}

#[derive(Default)]
struct SourceScopes {
    enclosing: Vec<Option<ScopePosition>>,
    use_enclosing: Vec<Option<usize>>,
    exported_transcribers: Vec<Range<usize>>,
    inner_scopes: Range<usize>,
    connected: bool,
    export_activity: ExportActivity,
    explicit_attachment: bool,
}

struct GeneratedBufferImport<'a> {
    scope: usize,
    path: ImportPath<'a>,
    name: &'a str,
    invocation: usize,
}

struct TypeScopes<'a> {
    files: &'a [ScreenFile<'a>],
    roots: BTreeMap<String, DependencyRoot>,
    local_extern_names: BTreeSet<&'a str>,
    extern_ratatui_names: BTreeSet<&'a str>,
    conditional_macro_names: BTreeSet<&'a str>,
    scopes: Vec<TypeScope<'a>>,
    sources: Vec<SourceScopes>,
    crate_root: Option<usize>,
    guard_pending: Vec<(usize, Range<usize>, usize, MatchesMacro)>,
    module_conflicts: BTreeMap<usize, BTreeSet<usize>>,
    unresolved_module_paths: BTreeMap<usize, BTreeSet<usize>>,
    nested_macro_limits: BTreeMap<usize, BTreeSet<usize>>,
    unknown_macro_prelude: bool,
    reached_includes: Vec<BTreeSet<(usize, usize, usize, usize)>>,
    include_tracking_limits: Vec<Option<usize>>,
    reached_paths: Vec<BTreeSet<(usize, usize, usize, usize)>>,
    generated_buffer_imports: Vec<GeneratedBufferImport<'a>>,
    path_tracking_limits: Vec<Option<usize>>,
}

impl<'a> TypeScopes<'a> {
    fn collect(
        files: &'a [ScreenFile<'a>],
        roots: BTreeMap<String, DependencyRoot>,
        paths: &ModulePaths<'a>,
        directories: &[Option<usize>],
        crate_root: Option<usize>,
        orphans: &[bool],
    ) -> Self {
        let scopes = files
            .iter()
            .enumerate()
            .map(|(source, file)| TypeScope {
                source,
                module: source,
                directory: if Some(source) == crate_root {
                    paths.parent_directory(file.path)
                } else {
                    directories[source]
                },
                ..TypeScope::default()
            })
            .collect();
        let mut graph = Self {
            files,
            roots,
            local_extern_names: BTreeSet::new(),
            extern_ratatui_names: BTreeSet::new(),
            conditional_macro_names: BTreeSet::new(),
            scopes,
            sources: (0..files.len()).map(|_| SourceScopes::default()).collect(),
            crate_root,
            guard_pending: Vec::new(),
            module_conflicts: BTreeMap::new(),
            unresolved_module_paths: BTreeMap::new(),
            nested_macro_limits: BTreeMap::new(),
            unknown_macro_prelude: false,
            reached_includes: (0..files.len()).map(|_| BTreeSet::new()).collect(),
            include_tracking_limits: vec![None; files.len()],
            reached_paths: (0..files.len()).map(|_| BTreeSet::new()).collect(),
            generated_buffer_imports: Vec::new(),
            path_tracking_limits: vec![None; files.len()],
        };
        if let Some(root) = graph.crate_root {
            graph.sources[root].connected = true;
            let mut pending = VecDeque::from([root]);
            while let Some(source) = pending.pop_front() {
                graph.collect_file(source, paths);
                graph.attach_children(source, &mut pending);
            }
        }
        for source in 0..files.len() {
            if orphans.get(source).copied().unwrap_or(false) {
                graph.collect_file(source, paths);
            }
        }
        graph.index_macro_exports();
        graph.index_scope_names(0);
        graph.resolve_deferred_macro_imports(0..graph.scopes.len());
        graph.resolve_generated_buffer_imports();
        let mut proven = Vec::new();
        for (scope, current) in graph.scopes.iter().enumerate() {
            for (&name, binding) in &current.bindings {
                if let TypeBinding::Import(import) = binding
                    && import.segments.len() == 3
                    && import.segments[1..] == ["buffer", "Buffer"]
                    && graph
                        .external_root_visible_ignoring_globs(
                            scope,
                            import.segments[0],
                            import.absolute,
                            true,
                            &mut AliasWork::Unlimited,
                        )
                        .unwrap_or(false)
                {
                    proven.push((scope, name));
                }
            }
        }
        for (scope, name) in proven {
            graph.scopes[scope]
                .bindings
                .insert(name, TypeBinding::RatatuiBuffer);
        }
        let mut pending = VecDeque::from(std::mem::take(&mut graph.guard_pending));
        while let Some((source, arguments, origin, kind)) = pending.pop_front() {
            let nested = graph.scopes[origin].guard_origin.is_some();
            let work = &mut if nested {
                AliasWork::Limited(4096)
            } else {
                AliasWork::Unlimited
            };
            let result = match kind {
                MatchesMacro::Prelude => {
                    graph
                        .matches_prelude_visible(origin, work)
                        .and_then(|visible| {
                            Ok(visible
                                && graph.textual_name_visible(
                                    origin,
                                    arguments.start.saturating_sub(2),
                                    "matches",
                                    work,
                                )?)
                        })
                }
                MatchesMacro::Absolute(root) => {
                    graph.matches_absolute_root_visible(origin, root, work)
                }
                MatchesMacro::Relative(root, start) => {
                    graph.matches_relative_standard_or_local(origin, root, start, work)
                }
                MatchesMacro::Named(name) => graph.matches_named_visible(origin, name, work),
                MatchesMacro::Qualified(start, name, absolute) => {
                    graph.matches_qualified_visible(origin, start, name, absolute, work)
                }
            };
            let visible = match result {
                Ok(visible) => visible,
                Err(AliasResolutionError::WorkLimit) if nested => {
                    graph
                        .nested_macro_limits
                        .entry(source)
                        .or_default()
                        .insert(arguments.start.saturating_sub(1));
                    false
                }
                Err(_) => false,
            };
            if visible {
                let mut enclosing = std::mem::take(&mut graph.sources[source].enclosing);
                mark_matches_pattern(
                    &graph.files[source],
                    arguments.clone(),
                    ScopePosition::MatchesPattern(origin, origin, kind),
                    graph.scopes[origin].self_receiver.is_some(),
                    &mut enclosing,
                );
                let guard_start = graph.scopes.len();
                graph.collect_matches_guard(source, arguments, origin, kind, paths, &mut enclosing);
                graph.index_scope_names(guard_start);
                graph.sources[source].enclosing = enclosing;
                graph.resolve_deferred_macro_imports(guard_start..graph.scopes.len());
                pending.extend(std::mem::take(&mut graph.guard_pending));
            }
        }
        graph
    }

    fn index_macro_exports(&mut self) {
        let Some(root) = self.crate_root else {
            return;
        };
        let names: BTreeSet<_> = self
            .scopes
            .iter()
            .filter(|scope| self.exports_active(scope))
            .flat_map(|scope| scope.potential_macro_exports.iter().copied())
            .collect();
        self.scopes[root].potential_macro_exports.extend(names);
    }

    fn resolve_generated_buffer_imports(&mut self) {
        let mut proven = Vec::new();
        for import in std::mem::take(&mut self.generated_buffer_imports) {
            let Some(&root) = import.path.segments.first() else {
                continue;
            };
            let mut work = AliasWork::Limited(ALIAS_WORK_LIMIT);
            let visible = if matches!(root, "crate" | "self" | "super") {
                match self.resolve_with_evidence(
                    import.scope,
                    import.path.segments.iter().copied(),
                    false,
                    RootEvidence::ManifestOnly,
                    &mut work,
                ) {
                    Ok(Some(TypeBinding::RatatuiBuffer)) => Ok(true),
                    Err(AliasResolutionError::WorkLimit) => Err(AliasResolutionError::WorkLimit),
                    _ => Ok(false),
                }
            } else {
                self.resolve_external_root(
                    import.scope,
                    root,
                    import.path.absolute,
                    false,
                    RootEvidence::ManifestOnly,
                    &mut work,
                )
            };
            match visible {
                Ok(true)
                | Err(
                    AliasResolutionError::AmbiguousCargoRoot
                    | AliasResolutionError::UncertainGlobRoot
                    | AliasResolutionError::UncertainGeneratedExternRoot,
                ) => proven.push((import.scope, import.name)),
                Err(AliasResolutionError::WorkLimit) => {
                    let source = self.scopes[import.scope].source;
                    self.path_tracking_limits[source].get_or_insert(import.invocation);
                }
                _ => {}
            }
        }
        for (scope, name) in proven {
            self.scopes[scope].generated_buffers.insert(name);
        }
    }

    fn exports_active(&self, scope: &TypeScope<'_>) -> bool {
        let source = &self.sources[scope.source];
        source.connected
            && source.export_activity == ExportActivity::Active
            && scope.export_activity == ExportActivity::Active
            && scope.guard_origin.is_none()
    }

    fn index_scope_names(&mut self, start: usize) {
        self.local_extern_names.extend(
            self.scopes[start..]
                .iter()
                .flat_map(|scope| scope.local_extern_aliases.keys().copied()),
        );
        self.conditional_macro_names.extend(
            self.scopes[start..]
                .iter()
                .flat_map(|scope| scope.textual_macros.conditional_names.keys().copied()),
        );
        self.extern_ratatui_names.extend(
            self.scopes[start..]
                .iter()
                .filter(|scope| {
                    scope.export_activity == ExportActivity::Active
                        && self.sources[scope.source].export_activity == ExportActivity::Active
                })
                .flat_map(|scope| &scope.extern_roots)
                .filter_map(|(&name, &dependency)| {
                    (name != "_"
                        && dependency
                            .and_then(|dependency| self.roots.get(dependency))
                            .is_some_and(|root| root.with_visible_name(name).may_be_ratatui()))
                    .then_some(name)
                }),
        );
    }

    fn resolve_deferred_macro_imports(&mut self, scopes: Range<usize>) {
        let mut confirmed = Vec::new();
        let mut all = Vec::new();
        for scope in scopes {
            let pending = std::mem::take(&mut self.scopes[scope].deferred_macro_imports);
            for deferred in pending {
                all.push((scope, deferred));
            }
        }
        let decisions = self.deferred_macro_visibility(&all);
        for ((scope, deferred), visible) in all.into_iter().zip(decisions) {
            if visible {
                confirmed.push((scope, deferred));
            } else {
                self.restore_deferred_macro(scope, deferred);
            }
        }
        let mut counts = BTreeMap::new();
        for (scope, deferred) in &confirmed {
            *counts.entry((*scope, deferred.name)).or_insert(0usize) += 1;
        }
        for (scope, deferred) in &confirmed {
            if counts.get(&(*scope, deferred.name)) != Some(&1)
                || self.scopes[*scope]
                    .unknown_macro_imports
                    .contains(deferred.name)
                || !self.other_imports_are_types(*scope, deferred.name)
            {
                continue;
            }
            if deferred.leaf.segments[1] == "include" {
                self.scopes[*scope]
                    .standard_include_visibility
                    .insert(deferred.name, deferred.visibility);
            }
            let root = StandardMacroRoot::from_name(deferred.leaf.segments[0]);
            let Some(root) = root else {
                let origin = (deferred.leaf.segments[0], deferred.leaf.absolute);
                if deferred.leaf.segments[1] == "matches" {
                    self.scopes[*scope]
                        .standard_matches_visibility
                        .insert(deferred.name, deferred.visibility);
                    self.scopes[*scope]
                        .aliased_matches_imports
                        .insert(deferred.name, origin);
                } else {
                    self.scopes[*scope]
                        .aliased_include_imports
                        .insert(deferred.name, origin);
                }
                continue;
            };
            let proof = if deferred.leaf.absolute {
                MatchesImport::Standard(root)
            } else {
                MatchesImport::RelativeStandard(root)
            };
            if deferred.leaf.segments[1] == "matches" {
                self.scopes[*scope]
                    .standard_matches_visibility
                    .insert(deferred.name, deferred.visibility);
                if deferred.name == "matches" {
                    self.scopes[*scope].matches_imported = proof;
                } else {
                    self.scopes[*scope]
                        .named_matches_imports
                        .insert(deferred.name, proof);
                }
            } else {
                self.scopes[*scope]
                    .named_include_imports
                    .insert(deferred.name, proof);
            }
        }
    }

    fn deferred_macro_visibility(&self, all: &[(usize, DeferredMacroImport<'_>)]) -> Vec<bool> {
        let mut pending = BTreeMap::<(usize, &str), Vec<usize>>::new();
        for (index, (scope, deferred)) in all.iter().enumerate() {
            pending
                .entry((*scope, deferred.name))
                .or_default()
                .push(index);
        }
        (0..all.len())
            .map(|index| self.deferred_macro_closure_visible(index, all, &pending))
            .collect()
    }

    fn deferred_macro_closure_visible(
        &self,
        index: usize,
        all: &[(usize, DeferredMacroImport<'_>)],
        pending: &BTreeMap<(usize, &str), Vec<usize>>,
    ) -> bool {
        enum Step {
            Resolve(usize),
            Confirm(usize),
        }

        let mut work = AliasWork::Limited(4096);
        let mut steps = vec![Step::Resolve(index)];
        let mut active = BTreeSet::new();
        let mut confirmed = BTreeSet::new();
        while let Some(step) = steps.pop() {
            let index = match step {
                Step::Confirm(index) => {
                    active.remove(&index);
                    confirmed.insert(index);
                    continue;
                }
                Step::Resolve(index) if confirmed.contains(&index) => continue,
                Step::Resolve(index) => index,
            };
            if !active.insert(index) {
                return false;
            }
            steps.push(Step::Confirm(index));
            let (scope, deferred) = &all[index];
            let visible = self.deferred_macro_visible(
                *scope,
                &deferred.leaf,
                &mut work,
                &mut |scope, name, work| {
                    for dependency in pending
                        .get(&(scope, name))
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|&dependency| dependency != index)
                    {
                        work.charge(1)?;
                        steps.push(Step::Resolve(dependency));
                    }
                    Ok(())
                },
            );
            if !visible.unwrap_or(false) {
                return false;
            }
        }
        true
    }

    fn deferred_macro_visible(
        &self,
        scope: usize,
        leaf: &PathLeaf<'_>,
        work: &mut AliasWork,
        visit: &mut impl FnMut(usize, &str, &mut AliasWork) -> Result<(), AliasResolutionError>,
    ) -> Result<bool, AliasResolutionError> {
        let name = leaf.segments[0];
        let Some(root) = StandardMacroRoot::from_name(name) else {
            return self.matches_aliased_root_bounded(scope, name, leaf.absolute, work, visit);
        };
        self.standard_root_import_visible(scope, root, leaf.absolute, work, visit)
    }

    fn standard_root_import_visible(
        &self,
        scope: usize,
        root: StandardMacroRoot,
        absolute: bool,
        work: &mut AliasWork,
        visit: &mut impl FnMut(usize, &str, &mut AliasWork) -> Result<(), AliasResolutionError>,
    ) -> Result<bool, AliasResolutionError> {
        if absolute {
            self.matches_absolute_root_visible(scope, root, work)
        } else {
            self.matches_standard_root_visiting(scope, root, work, visit)
        }
    }

    fn restore_deferred_macro(&mut self, scope: usize, deferred: DeferredMacroImport<'a>) {
        match deferred.visibility {
            Some(true) => {
                self.scopes[scope].public_bindings.insert(deferred.name);
            }
            None => {
                self.scopes[scope]
                    .uncertain_visibility
                    .insert(deferred.name);
            }
            Some(false) => {}
        }
        let leaf = deferred.leaf;
        if let Some((name, line)) = leaf.rename {
            self.scopes[scope].renamed.push((name, line, leaf.terminal));
        }
        let import = ImportPath {
            segments: leaf.segments,
            absolute: leaf.absolute,
        };
        self.scopes[scope]
            .import_candidates
            .entry(deferred.name)
            .or_default()
            .push(ImportPath {
                segments: import.segments.clone(),
                absolute: import.absolute,
            });
        self.scopes[scope].bind(deferred.name, TypeBinding::Import(import));
    }

    fn other_imports_are_types(&self, scope: usize, name: &str) -> bool {
        let Some(candidates) = self.scopes[scope].import_candidates.get(name) else {
            return true;
        };
        let mut budget = 4096usize;
        let mut work = AliasWork::Unlimited;
        candidates.iter().all(|path| {
            let standard_crate = path.absolute
                && matches!(path.segments.as_slice(), ["std" | "core"])
                && StandardMacroRoot::from_name(path.segments[0]).is_some_and(|root| {
                    self.matches_absolute_root_visible(scope, root, &mut work)
                        .unwrap_or(false)
                });
            let direct_buffer = path.segments.len() == 3
                && path.segments[1..] == ["buffer", "Buffer"]
                && self
                    .external_root_visible_ignoring_globs(
                        scope,
                        path.segments[0],
                        path.absolute,
                        true,
                        &mut work,
                    )
                    .unwrap_or(false);
            standard_crate
                || direct_buffer
                || self
                    .explicit_type_shadow(scope, path, &mut budget, &mut work)
                    .unwrap_or(false)
        })
    }

    fn source_scopes(&self, source: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::once(source)
            .chain(self.sources[source].inner_scopes.clone())
            .filter(|scope| self.scopes[*scope].guard_origin.is_none())
    }

    fn attach_children(&mut self, source: usize, pending: &mut VecDeque<usize>) {
        let links: Vec<_> = self
            .source_scopes(source)
            .flat_map(|scope| {
                self.scopes[scope]
                    .bindings
                    .values()
                    .filter_map(move |binding| match binding {
                        TypeBinding::FileModule(child) => Some((scope, *child)),
                        _ => None,
                    })
            })
            .collect();
        for (scope, child) in links {
            if !self.sources[child.source].connected {
                self.scopes[child.source].module_parent = Some(scope);
                self.scopes[child.source].directory = Some(child.directory);
                self.scopes[child.source].matches_textual = child.matches_textual;
                self.scopes[child.source].textual_macros.parent = Some((scope, child.declaration));
                self.sources[child.source].export_activity =
                    if self.sources[source].export_activity == ExportActivity::Active {
                        self.scopes[scope].export_activity
                    } else {
                        ExportActivity::Disabled
                    };
                self.sources[child.source].connected = true;
                self.sources[child.source].explicit_attachment = child.explicit;
                pending.push_back(child.source);
            } else if (child.explicit || self.sources[child.source].explicit_attachment)
                && self.scopes[child.source].textual_macros.parent
                    != Some((scope, child.declaration))
            {
                self.module_conflicts
                    .entry(source)
                    .or_default()
                    .insert(child.declaration);
            }
        }
    }

    fn collect_matches_guard(
        &mut self,
        source: usize,
        arguments: Range<usize>,
        origin: usize,
        kind: MatchesMacro,
        paths: &ModulePaths<'a>,
        enclosing: &mut [Option<ScopePosition>],
    ) {
        let file = &self.files[source];
        let Some(pattern) = matches_pattern(file, arguments.clone()) else {
            return;
        };
        if let Some(scrutinee) = matches_scrutinee(file, arguments.clone()) {
            self.collect_matches_expression(source, scrutinee, origin, kind, paths, enclosing);
        }
        if file.tokens[pattern.end].is_keyword("if") {
            self.collect_matches_expression(
                source,
                pattern.end + 1..arguments.end - 1,
                origin,
                kind,
                paths,
                enclosing,
            );
        }
    }

    fn collect_matches_expression(
        &mut self,
        source: usize,
        expression: Range<usize>,
        origin: usize,
        kind: MatchesMacro,
        paths: &ModulePaths<'a>,
        enclosing: &mut [Option<ScopePosition>],
    ) {
        let file = &self.files[source];
        let limit = expression.end;
        let root = self.scopes.len();
        self.scopes.push(TypeScope {
            source,
            parent: Some(origin),
            module: self.scopes[origin].module,
            directory: self.scopes[origin].directory,
            self_receiver: self.scopes[origin].self_receiver,
            inherited_type_parameters: self.scopes[origin].inherited_type_parameters,
            guard_origin: Some(origin),
            textual_macros: TextualMacros {
                parent: Some((origin, expression.start)),
                ..TextualMacros::default()
            },
            ..TypeScope::default()
        });
        let mut stack = vec![root];
        let mut receivers = BTreeMap::new();
        let mut impl_bodies = BTreeSet::new();
        let mut impl_scopes = BTreeSet::new();
        let mut index = expression.start;
        while index < limit {
            let scope = *stack.last().unwrap_or(&root);
            let token = &file.tokens[index];
            if let Some(open) = opaque_group_open(&file.tokens, index) {
                if let Some(kind) = matches_macro(&file.tokens, index)
                    && let Some(end) = file.group_ends[open]
                {
                    self.guard_pending.push((source, open..end, scope, kind));
                }
                if token.is_punct('!')
                    && file.tokens[index - 1].is_keyword("macro_rules")
                    && !macro_item_disabled(&file.tokens, index - 1)
                    && let Some(name) = file.tokens.get(index + 1).and_then(Token::ident)
                {
                    self.scopes[scope].record_textual_macro(&file.tokens, name, index);
                    self.scopes[scope].record_macro_forwarder(
                        file,
                        name,
                        index,
                        open,
                        file.group_ends[open].unwrap_or(limit),
                    );
                }
                index = file.group_ends[open].unwrap_or(limit).min(limit);
                continue;
            }
            if let Some(end) = template_item_end(file, index, limit) {
                let Some(anchor) = executable_item_anchor(&file.tokens, index) else {
                    index = end;
                    continue;
                };
                if macro_item_disabled(&file.tokens, anchor)
                    || has_macro_attribute(&file.tokens, anchor, |attribute| {
                        !(inert_lint_attribute(attribute)
                            || cfg_always_active(attribute)
                            || module_metadata_attribute(attribute)
                            || token.is_keyword("fn") && inline_function_attribute(attribute))
                    })
                {
                    index = end;
                    continue;
                }
                if !record_item_receiver(
                    file,
                    index,
                    limit,
                    impl_scopes.contains(&scope),
                    &mut receivers,
                    &mut impl_bodies,
                ) {
                    index = end;
                    continue;
                }
            }
            enclosing[index] = Some(ScopePosition::MatchesPattern(scope, origin, kind));
            if token.is_punct('{') {
                let receiver = receivers.remove(&index).unwrap_or(SelfReceiver::Inherit);
                let child = self.enter_scope(source, index, scope, paths, receiver, 0);
                if impl_bodies.remove(&index) {
                    impl_scopes.insert(child);
                }
                stack.push(child);
            } else if token.is_punct('}') && stack.len() > 1 {
                stack.pop();
            } else if token.is_keyword("use") {
                index = self.scopes[scope].import(&file.tokens, index).min(limit);
                continue;
            } else if ["type", "struct", "enum", "union"]
                .iter()
                .any(|keyword| token.is_keyword(keyword))
            {
                self.scopes[scope].bind_item(file, index, None);
            }
            index += 1;
        }
    }

    fn collect_file(&mut self, source: usize, paths: &ModulePaths<'a>) {
        let file = &self.files[source];
        let tokens = &file.tokens;
        let receiver_scopes = self_receiver_scopes(file);
        let inner_start = self.scopes.len();
        let mut tracking = FileMacroTracking {
            enclosing: vec![None; tokens.len()],
            ..FileMacroTracking::default()
        };
        let mut use_enclosing = vec![None; tokens.len()];
        let mut stack = vec![source];
        let mut disabled_end = 0;
        let mut index = 0;
        while let Some(token) = tokens.get(index) {
            let scope = *stack.last().unwrap_or(&source);
            if let Some(open) = opaque_group_open(tokens, index) {
                index = self.collect_opaque_group(
                    source,
                    scope,
                    index,
                    open,
                    disabled_end,
                    &mut tracking,
                );
                continue;
            }
            tracking.enclosing[index] = Some(ScopePosition::Rust(scope));
            disabled_end = disabled_export_end(file, index, disabled_end);
            if token.is_punct('{') {
                let receiver = receiver_scopes[index];
                stack.push(self.enter_scope(source, index, scope, paths, receiver, disabled_end));
                tracking.enter_block();
            } else if token.is_punct('}') && stack.len() > 1 {
                stack.pop();
                tracking.leave_block();
                let child = &self.scopes[scope];
                if child.matches_to_parent {
                    tracking.observe_import(index);
                    let imports_matches = child.matches_textual;
                    let parent = *stack.last().unwrap_or(&source);
                    self.scopes[parent].matches_textual |= imports_matches;
                    self.scopes[parent]
                        .textual_macros
                        .unknown_at
                        .get_or_insert(index);
                }
            } else if token.is_ident("use") {
                let end = self.scopes[scope].import(tokens, index);
                use_enclosing[index..end].fill(Some(scope));
                index = end;
                continue;
            } else {
                if token.is_keyword("mod")
                    && tokens.get(index + 2).is_some_and(|end| end.is_punct(';'))
                    && imports_macro_rules(tokens, index)
                    && !macro_item_disabled(tokens, index)
                {
                    tracking.observe_import(index);
                    let imports_matches = self.file_may_import_matches(source, scope, index, paths);
                    self.scopes[scope].matches_textual |= imports_matches;
                    self.scopes[scope]
                        .textual_macros
                        .unknown_at
                        .get_or_insert(index);
                }
                if token.is_keyword("extern")
                    && has_macro_attribute(tokens, index, extern_macro_use_attribute)
                    && !macro_item_disabled(tokens, index)
                {
                    tracking.local_includes.observe_import(index);
                    tracking.local_paths.observe_import(index);
                    self.record_extern_macro_use(tokens, index, scope);
                }
                if token.is_keyword("mod")
                    && tokens.get(index + 2).is_some_and(|end| end.is_punct(';'))
                    && self.sources[source].connected
                    && scope == self.scopes[scope].module
                    && !macro_item_disabled(tokens, index)
                    && let ModulePathAttr::Known(path) = module_path_attribute(tokens, index)
                    && let Some(base) = self.module_attribute_base(source, scope, paths)
                    && ModulePaths::parent_file_candidate(base, path)
                {
                    self.unresolved_module_paths
                        .entry(source)
                        .or_default()
                        .insert(index);
                }
                let file_module = self.file_module(source, scope, index, paths);
                self.scopes[scope].bind_item(file, index, file_module);
            }
            index += 1;
        }
        self.sources[source].enclosing = tracking.enclosing;
        self.include_tracking_limits[source] = tracking.local_includes.overflow_at;
        self.path_tracking_limits[source] = tracking.local_paths.overflow_at;
        self.sources[source].use_enclosing = use_enclosing;
        self.sources[source].exported_transcribers = tracking.exported_transcribers;
        self.sources[source].inner_scopes = inner_start..self.scopes.len();
    }

    fn collect_opaque_group(
        &mut self,
        source: usize,
        scope: usize,
        index: usize,
        open: usize,
        disabled_end: usize,
        tracking: &mut FileMacroTracking<'a>,
    ) -> usize {
        let file = &self.files[source];
        let tokens = &file.tokens;
        let token = &tokens[index];
        let group_end = file.group_ends[open];
        let end = group_end.unwrap_or(tokens.len());
        tracking.enclosing[index..end].fill(Some(ScopePosition::Opaque(scope)));
        let scope_state = &mut self.scopes[scope];
        let active = index >= disabled_end
            && scope_state.export_activity == ExportActivity::Active
            && self.sources[source].export_activity == ExportActivity::Active;
        tracking
            .exported_transcribers
            .extend(record_macro_declaration(
                file,
                scope_state,
                index,
                open..end,
                active,
            ));
        scope_state.matches_textual |= token.is_punct('!')
            && tokens[index - 1].is_ident("macro_rules")
            && tokens[index + 1].is_ident("matches")
            && !macro_conditionally_active(tokens, index - 1)
            && !macro_item_disabled(tokens, index - 1);
        if group_end.is_none() {
            return end;
        }
        if let Some(transcriber) =
            tracking
                .local_macros
                .observe(file, index, open..end, scope_state.self_receiver)
        {
            mark_local_macro_arm(file, transcriber, scope, &mut tracking.enclosing);
        }
        self.reached_includes[source].extend(
            tracking
                .local_includes
                .observe(file, index, open..end, scope, local_include_sites)
                .into_iter()
                .map(|(definition, site)| {
                    include_occurrence((definition, site.token()), scope, index)
                }),
        );
        for (definition, site) in
            tracking
                .local_paths
                .observe_paths(file, index, open..end, scope, &self.roots)
        {
            match site {
                LocalMacroSite::Reference(site) => {
                    self.reached_paths[source].insert(include_occurrence(
                        (definition, site),
                        scope,
                        index,
                    ));
                }
                LocalMacroSite::Extern(site) if active => {
                    if let Some(name) = tokens[site].ident() {
                        scope_state.generated_extern_roots.insert(name);
                    }
                }
                LocalMacroSite::BufferImport { path, name } if active => {
                    if let Some(name) = tokens[name].ident() {
                        self.generated_buffer_imports.push(GeneratedBufferImport {
                            scope,
                            path,
                            name,
                            invocation: index - 1,
                        });
                    }
                }
                LocalMacroSite::WorkLimit(_) if active => {
                    tracking.local_paths.overflow_at.get_or_insert(index - 1);
                }
                _ => {}
            }
        }
        if let Some(kind) = matches_macro(tokens, index)
            && (!matches!(kind, MatchesMacro::Prelude) || !scope_state.matches_textual)
        {
            mark_matches_pattern(
                file,
                open..end,
                ScopePosition::MatchesPattern(scope, scope, kind),
                scope_state.self_receiver.is_some(),
                &mut tracking.enclosing,
            );
            self.guard_pending.push((source, open..end, scope, kind));
        }
        if active
            && scope_state.self_receiver.is_some()
            && token.is_punct('!')
            && !is_path_separator(tokens, index.wrapping_sub(3))
            && !macro_item_disabled(tokens, index - 1)
            && tokens[index - 1].ident().is_some_and(|name| {
                self.forwarded_fragment_at(scope, index - 1, name)
                    == Some(ForwardedFragment::Pattern)
            })
        {
            mark_pattern(
                file,
                open + 1..end - 1,
                ScopePosition::Rust(scope),
                true,
                &mut tracking.enclosing,
            );
        }
        end
    }

    fn record_extern_macro_use(&mut self, tokens: &[Token], index: usize, scope: usize) {
        let root = tokens
            .get(index + 2)
            .and_then(Token::ident)
            .and_then(StandardMacroRoot::from_name);
        if let Some(root) = root
            && tokens.get(index + 1).is_some_and(|t| t.is_keyword("crate"))
            && has_macro_attribute(tokens, index, standard_matches_macro_use)
            && !has_macro_attribute(tokens, index, |a| {
                !inert_lint_attribute(a) && !standard_matches_macro_use(a)
            })
        {
            self.scopes[scope]
                .textual_macros
                .standard_matches
                .push((index, root));
        } else {
            self.unknown_macro_prelude = true;
        }
    }

    fn file_module(
        &self,
        source: usize,
        scope: usize,
        declaration: usize,
        paths: &ModulePaths<'a>,
    ) -> Option<FileModule> {
        let tokens = &self.files[source].tokens;
        let module = &self.scopes[scope];
        if !self.sources[source].connected
            || scope != module.module
            || !tokens[declaration].is_ident("mod")
            || !tokens.get(declaration + 2)?.is_punct(';')
        {
            return None;
        }
        let mut child = match module_path_attribute(tokens, declaration) {
            ModulePathAttr::Absent => {
                paths.file(module.directory?, tokens.get(declaration + 1)?.ident()?)?
            }
            ModulePathAttr::Known(path) => {
                paths.explicit_file(self.module_attribute_base(source, scope, paths)?, path)?
            }
            ModulePathAttr::Unknown => return None,
        };
        child.matches_textual = module.matches_textual;
        child.declaration = declaration;
        Some(child)
    }

    fn module_attribute_base<'p>(
        &'p self,
        source: usize,
        scope: usize,
        paths: &'p ModulePaths<'_>,
    ) -> Option<&'p Path> {
        if scope == source {
            self.files[source].path.parent()
        } else {
            Some(&paths.directories[self.scopes[scope].directory?].path)
        }
    }

    fn file_may_import_matches(
        &self,
        source: usize,
        scope: usize,
        declaration: usize,
        paths: &ModulePaths<'a>,
    ) -> bool {
        let module = &self.scopes[scope];
        let tokens = &self.files[source].tokens;
        if self.sources[source].connected
            && scope == module.module
            && matches!(
                module_path_attribute(tokens, declaration),
                ModulePathAttr::Known(_)
            )
        {
            return self
                .file_module(source, scope, declaration, paths)
                .is_none_or(|child| self.files[child.source].may_supply_matches);
        }
        if !self.sources[source].connected
            || scope != module.module
            || has_macro_attribute(tokens, declaration, |attribute| {
                !macro_use_attribute(attribute)
                    && !inert_lint_attribute(attribute)
                    && !inert_module_metadata(attribute)
            })
        {
            return true;
        }
        module
            .directory
            .zip(tokens.get(declaration + 1).and_then(Token::ident))
            .and_then(|(directory, name)| paths.file(directory, name))
            .is_none_or(|child| self.files[child.source].may_supply_matches)
    }

    fn enter_scope(
        &mut self,
        source: usize,
        open: usize,
        parent: usize,
        paths: &ModulePaths<'a>,
        receiver: SelfReceiver,
        disabled_end: usize,
    ) -> usize {
        let tokens = &self.files[source].tokens;
        let child = self.scopes.len();
        let enclosing_module = self.scopes[parent].module;
        let module = open
            .checked_sub(2)
            .filter(|&index| tokens[index].is_ident("mod"))
            .and_then(|index| tokens[index + 1].ident().map(|name| (index, name)));
        let directory = module.and_then(|(declaration, name)| {
            if macro_item_disabled(tokens, declaration) {
                return None;
            }
            if uncertain_module_binding(tokens, declaration) {
                self.scopes[parent].conditional_roots.insert(name);
            }
            let path_attribute = module_path_attribute(tokens, declaration);
            let attributed = matches!(path_attribute, ModulePathAttr::Unknown);
            let binding = if attributed {
                TypeBinding::Unresolved
            } else {
                TypeBinding::InlineModule(child)
            };
            if glob_visible(tokens, declaration) && !attributed {
                self.scopes[parent].public_bindings.insert(name);
            } else if glob_visibility(tokens, declaration).is_none() || attributed {
                self.scopes[parent].uncertain_visibility.insert(name);
            }
            self.scopes[parent].bind(name, binding);
            if attributed {
                return None;
            }
            match path_attribute {
                ModulePathAttr::Absent => {
                    paths.child(self.scopes[enclosing_module].directory?, name)
                }
                ModulePathAttr::Known(path) => paths.explicit_directory(
                    self.module_attribute_base(source, enclosing_module, paths)?,
                    path,
                ),
                ModulePathAttr::Unknown => None,
            }
        });
        let self_receiver = if module.is_some() {
            None
        } else {
            receiver.resolve(self.scopes[parent].self_receiver)
        };
        self.scopes.push(TypeScope {
            source,
            parent: module.is_none().then_some(parent),
            export_activity: if open < disabled_end
                || self.scopes[parent].export_activity == ExportActivity::Disabled
                || module.is_some_and(|(declaration, _)| macro_item_disabled(tokens, declaration))
            {
                ExportActivity::Disabled
            } else {
                ExportActivity::Active
            },
            module: if module.is_some() {
                child
            } else {
                enclosing_module
            },
            module_parent: module.map(|_| enclosing_module),
            directory,
            self_receiver,
            inherited_type_parameters: if module.is_some() {
                InheritedParameters::None
            } else if !matches!(receiver, SelfReceiver::Inherit) {
                InheritedParameters::Unknown
            } else {
                self.scopes[parent].inherited_type_parameters
            },
            guard_origin: self.scopes[parent].guard_origin,
            matches_textual: self.scopes[parent].matches_textual,
            textual_macros: TextualMacros {
                parent: Some((parent, open)),
                ..TextualMacros::default()
            },
            matches_to_parent: module.is_some_and(|(declaration, _)| {
                imports_macro_rules(tokens, declaration)
                    && !macro_item_disabled(tokens, declaration)
            }),
            ..TypeScope::default()
        });
        child
    }

    fn glob_module_binding(
        &self,
        mut owner: usize,
        name: &str,
        first: bool,
        mut resolving_glob: Option<&ImportPath<'a>>,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<Option<(usize, &TypeBinding<'a>)>, AliasResolutionError> {
        loop {
            let local = &self.scopes[owner];
            if let Some(binding) = local.bindings.get(name) {
                return Ok(Some((owner, binding)));
            }
            let only_own_glob = resolving_glob.is_some_and(|path| {
                !local.glob_paths.unknown
                    && matches!(local.glob_paths.known.as_slice(), [glob]
                        if std::ptr::eq(path, &glob.path))
            });
            if !first || local.glob_import && !only_own_glob {
                return Ok(None);
            }
            let Some(parent) = local.parent else {
                return Ok(None);
            };
            *budget = budget
                .checked_sub(1)
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge(1)?;
            owner = parent;
            resolving_glob = None;
        }
    }

    fn explicit_type_shadow(
        &self,
        scope: usize,
        import: &ImportPath<'a>,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        *budget = budget
            .checked_sub(import.segments.len())
            .ok_or(AliasResolutionError::WorkLimit)?;
        work.charge(import.segments.len())?;
        let initial: VecDeque<_> = import.segments.iter().copied().collect();
        let mut pending = vec![(scope, import.absolute, true, initial, BTreeSet::new())];
        while let Some(state) = pending.pop() {
            if self.explicit_type_branch(state, &mut pending, budget, work)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn explicit_type_branch(
        &self,
        (mut current, mut absolute, mut first, mut path, mut visited): ExplicitState<'a>,
        pending: &mut Vec<ExplicitState<'a>>,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        while let Some(name) = path.pop_front() {
            *budget = budget
                .checked_sub(name.len() + 1)
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge_name(name)?;
            if absolute {
                break;
            }
            if first && name == "crate" {
                let source = self.scopes[current].source;
                let Some(root) = self.crate_root.filter(|root| {
                    source == *root || self.sources[source].connected && work.permits_file_modules()
                }) else {
                    break;
                };
                current = root;
                if path.is_empty() {
                    return Ok(true);
                }
                first = false;
                continue;
            }
            if first && name == "self" {
                current = self.scopes[current].module;
                if path.is_empty() {
                    return Ok(true);
                }
                first = path.front() == Some(&"super");
                continue;
            }
            if first && name == "super" {
                let Some(parent) = self.super_module(current, &mut VecDeque::new(), work)? else {
                    break;
                };
                current = parent;
                if path.is_empty() {
                    return Ok(true);
                }
                first = path.front() == Some(&"super");
                continue;
            }
            let Some((owner, binding)) =
                self.glob_module_binding(current, name, first, None, budget, work)?
            else {
                break;
            };
            match binding {
                TypeBinding::Import(next) => {
                    if !visited.insert((owner, name)) {
                        break;
                    }
                    *budget = budget
                        .checked_sub(next.segments.len())
                        .ok_or(AliasResolutionError::WorkLimit)?;
                    work.charge(next.segments.len())?;
                    for segment in next.segments.iter().rev() {
                        path.push_front(segment);
                    }
                    current = owner;
                    absolute = next.absolute;
                    first = true;
                }
                TypeBinding::UnresolvedImport => {
                    if !visited.insert((owner, name)) {
                        break;
                    }
                    let Some(candidates) = self.scopes[owner].import_candidates.get(name) else {
                        break;
                    };
                    for candidate in candidates {
                        let cost = path
                            .len()
                            .saturating_add(visited.len())
                            .saturating_add(candidate.segments.len())
                            .saturating_add(1);
                        *budget = budget
                            .checked_sub(cost)
                            .ok_or(AliasResolutionError::WorkLimit)?;
                        work.charge(cost)?;
                        let next_path = candidate.segments.iter().chain(&path).copied().collect();
                        pending.push((owner, candidate.absolute, true, next_path, visited.clone()));
                    }
                    break;
                }
                TypeBinding::InlineModule(child) => {
                    if path.is_empty() {
                        return Ok(true);
                    }
                    current = *child;
                    first = false;
                }
                TypeBinding::FileModule(child)
                    if work.permits_file_modules()
                        && self.scopes[child.source].module_parent == Some(owner)
                        && self.scopes[child.source].directory == Some(child.directory)
                        && self.scopes[child.source].textual_macros.parent
                            == Some((owner, child.declaration)) =>
                {
                    if path.is_empty() {
                        return Ok(true);
                    }
                    current = child.source;
                    first = false;
                }
                TypeBinding::Alias(_)
                | TypeBinding::Nominal
                | TypeBinding::NominalEnum(_)
                | TypeBinding::RatatuiBuffer
                    if path.is_empty() =>
                {
                    return Ok(true);
                }
                _ => break,
            }
        }
        Ok(false)
    }

    fn glob_module(
        &self,
        scope: usize,
        path: &ImportPath<'a>,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<Option<GlobTarget<'_, 'a>>, AliasResolutionError> {
        if path.absolute || path.segments.is_empty() {
            return Ok(None);
        }
        let mut current = scope;
        let mut first = true;
        for (index, name) in path.segments.iter().enumerate() {
            *budget = budget
                .checked_sub(name.len() + 1)
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge_name(name)?;
            if first && *name == "crate" {
                let source = self.scopes[current].source;
                let Some(root) = self.crate_root.filter(|root| {
                    source == *root || self.sources[source].connected && work.permits_file_modules()
                }) else {
                    return Ok(None);
                };
                current = root;
            } else if first && *name == "self" {
                current = self.scopes[current].module;
            } else if first && *name == "super" {
                let Some(parent) = self.super_module(current, &mut VecDeque::new(), work)? else {
                    return Ok(None);
                };
                current = parent;
            } else {
                let Some((owner, binding)) =
                    self.glob_module_binding(current, name, first, Some(path), budget, work)?
                else {
                    return Ok(None);
                };
                match binding {
                    TypeBinding::InlineModule(child) => current = *child,
                    TypeBinding::FileModule(child)
                        if work.permits_file_modules()
                            && self.scopes[child.source].module_parent == Some(owner)
                            && self.scopes[child.source].directory == Some(child.directory)
                            && self.scopes[child.source].textual_macros.parent
                                == Some((owner, child.declaration)) =>
                    {
                        current = child.source;
                    }
                    TypeBinding::NominalEnum(variants) if index + 1 == path.segments.len() => {
                        return Ok(Some(GlobTarget::Enum(owner, name, variants)));
                    }
                    _ => return Ok(None),
                }
            }
            first = false;
        }
        Ok(Some(GlobTarget::Module(current)))
    }

    fn enum_glob_contains(
        variants: &EnumVariants<'_>,
        name: &str,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<VariantLookup, AliasResolutionError> {
        *budget = budget
            .checked_sub(name.len() + 1)
            .ok_or(AliasResolutionError::WorkLimit)?;
        work.charge_name(name)?;
        Ok(if variants.named.contains(name) {
            VariantLookup::Named
        } else if variants.complete && !variants.occupied.contains(name) {
            VariantLookup::Absent
        } else {
            VariantLookup::Unknown
        })
    }

    fn glob_nominal_identity<'b>(
        &'b self,
        mut owner: usize,
        mut name: &'b str,
        mut binding: &'b TypeBinding<'a>,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<Option<GlobIdentity<'b>>, AliasResolutionError> {
        let mut visited = BTreeSet::new();
        loop {
            *budget = budget
                .checked_sub(name.len().saturating_add(1))
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge_name(name)?;
            if !visited.insert((owner, name)) || self.scopes[owner].conditional_roots.contains(name)
            {
                return Ok(None);
            }
            match binding {
                TypeBinding::Nominal | TypeBinding::NominalEnum(_) => {
                    return Ok(Some(GlobIdentity::Binding(owner, name)));
                }
                TypeBinding::Import(import) if !import.absolute => {
                    let Some((&last, prefix)) = import.segments.split_last() else {
                        return Ok(None);
                    };
                    match self.glob_nominal_import_target(owner, prefix, last, budget, work)? {
                        GlobNominalTarget::Binding(next_owner, next_binding) => {
                            owner = next_owner;
                            name = last;
                            binding = next_binding;
                        }
                        GlobNominalTarget::Variant(enum_owner, enum_name, variant) => {
                            return Ok(Some(GlobIdentity::Variant(enum_owner, enum_name, variant)));
                        }
                        GlobNominalTarget::Unknown => return Ok(None),
                    }
                }
                _ => return Ok(None),
            }
        }
    }

    fn glob_nominal_import_target(
        &self,
        owner: usize,
        prefix: &[&'a str],
        last: &'a str,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<GlobNominalTarget<'_, 'a>, AliasResolutionError> {
        if prefix.is_empty() {
            return Ok(self
                .glob_module_binding(owner, last, true, None, budget, work)?
                .map_or(GlobNominalTarget::Unknown, |(owner, binding)| {
                    GlobNominalTarget::Binding(owner, binding)
                }));
        }
        *budget = budget
            .checked_sub(prefix.len())
            .ok_or(AliasResolutionError::WorkLimit)?;
        work.charge(prefix.len())?;
        let path = ImportPath {
            segments: prefix.to_vec(),
            absolute: false,
        };
        Ok(match self.glob_module(owner, &path, budget, work)? {
            Some(GlobTarget::Module(module)) => self
                .glob_module_binding(module, last, false, None, budget, work)?
                .map_or(GlobNominalTarget::Unknown, |(owner, binding)| {
                    GlobNominalTarget::Binding(owner, binding)
                }),
            Some(GlobTarget::Enum(enum_owner, enum_name, variants))
                if matches!(
                    Self::enum_glob_contains(variants, last, budget, work)?,
                    VariantLookup::Named
                ) =>
            {
                GlobNominalTarget::Variant(enum_owner, enum_name, last)
            }
            _ => GlobNominalTarget::Unknown,
        })
    }

    fn glob_same_identity<'b>(
        &'b self,
        name: &'b str,
        left: (GlobIdentity<'b>, usize, &'b TypeBinding<'a>),
        right: (GlobIdentity<'b>, usize, &'b TypeBinding<'a>),
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if left.0 == right.0 {
            return Ok(true);
        }
        let resolve = |item: (GlobIdentity<'b>, usize, &'b TypeBinding<'a>),
                       budget: &mut usize,
                       work: &mut AliasWork| {
            if matches!(item.0, GlobIdentity::Binding(..)) {
                Ok(self
                    .glob_nominal_identity(item.1, name, item.2, budget, work)?
                    .unwrap_or(item.0))
            } else {
                Ok(item.0)
            }
        };
        Ok(resolve(left, budget, work)? == resolve(right, budget, work)?)
    }

    fn glob_merge_candidate<'b>(
        &'b self,
        name: &'b str,
        found: &mut Option<(GlobIdentity<'b>, usize, &'b TypeBinding<'a>)>,
        candidate: (GlobIdentity<'b>, usize, &'b TypeBinding<'a>),
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if let Some(previous) = *found {
            return self.glob_same_identity(name, previous, candidate, budget, work);
        }
        *found = Some(candidate);
        Ok(true)
    }

    fn glob_binding<'b>(
        &'b self,
        scope: usize,
        name: &'b str,
        export: bool,
        work: &mut AliasWork,
    ) -> Result<GlobLookup<'b, 'a>, AliasResolutionError> {
        let mut budget = 4096usize;
        self.glob_binding_with_budget(scope, name, export, &mut budget, work)
    }

    fn glob_binding_with_budget<'b>(
        &'b self,
        scope: usize,
        name: &'b str,
        export: bool,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<GlobLookup<'b, 'a>, AliasResolutionError> {
        self.glob_binding_visiting(scope, name, export, budget, work, &mut |_, _, _| Ok(()))
    }

    fn glob_binding_visiting<'b>(
        &'b self,
        scope: usize,
        name: &'b str,
        export: bool,
        budget: &mut usize,
        work: &mut AliasWork,
        visit: &mut impl FnMut(usize, &str, &mut AliasWork) -> Result<(), AliasResolutionError>,
    ) -> Result<GlobLookup<'b, 'a>, AliasResolutionError> {
        let mut pending = vec![GlobVisit::Enter(scope, export)];
        let mut active = BTreeSet::new();
        let mut complete = BTreeSet::new();
        let mut found = None;
        while let Some(event) = pending.pop() {
            *budget = budget
                .checked_sub(name.len() + 1)
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge_name(name)?;
            let (current, export) = match event {
                GlobVisit::Exit(current, export) => {
                    active.remove(&(current, export));
                    complete.insert((current, export));
                    continue;
                }
                GlobVisit::Enter(current, export) => (current, export),
            };
            if complete.contains(&(current, export)) {
                continue;
            }
            if !active.insert((current, export)) {
                return Ok(GlobLookup::Unknown);
            }
            if current != scope {
                visit(current, name, work)?;
            }
            pending.push(GlobVisit::Exit(current, export));
            let entry = &self.scopes[current];
            if current != scope
                && (entry.unclassified_types.contains(name)
                    || entry.extern_roots.contains_key(name))
            {
                return Ok(GlobLookup::Unknown);
            }
            if current != scope && entry.uncertain_visibility.contains(name) {
                return Ok(GlobLookup::Unknown);
            }
            if current != scope
                && let Some(binding) = entry.bindings.get(name)
            {
                if !entry.public_bindings.contains(name) {
                    continue;
                }
                let candidate = GlobIdentity::Binding(current, name);
                if !self.glob_merge_candidate(
                    name,
                    &mut found,
                    (candidate, current, binding),
                    budget,
                    work,
                )? {
                    return Ok(GlobLookup::Unknown);
                }
                continue;
            }
            if entry.glob_paths.unknown {
                return Ok(GlobLookup::Unknown);
            }
            for glob in &entry.glob_paths.known {
                *budget = budget
                    .checked_sub(1)
                    .ok_or(AliasResolutionError::WorkLimit)?;
                work.charge(1)?;
                if export && glob.public == Some(false) {
                    continue;
                }
                if export && glob.public.is_none() {
                    return Ok(GlobLookup::Unknown);
                }
                let Some(target) = self.glob_module(current, &glob.path, budget, work)? else {
                    return Ok(GlobLookup::Unknown);
                };
                let variant = match &target {
                    GlobTarget::Enum(_, _, variants) => {
                        Some(Self::enum_glob_contains(variants, name, budget, work)?)
                    }
                    GlobTarget::Module(_) => None,
                };
                match (target, variant) {
                    (GlobTarget::Module(target), _) => pending.push(GlobVisit::Enter(target, true)),
                    (GlobTarget::Enum(..), Some(VariantLookup::Absent)) => {}
                    (GlobTarget::Enum(owner, enum_name, _), Some(VariantLookup::Named))
                        if !self.glob_merge_candidate(
                            name,
                            &mut found,
                            (
                                GlobIdentity::Variant(owner, enum_name, name),
                                owner,
                                &TypeBinding::Nominal,
                            ),
                            budget,
                            work,
                        )? =>
                    {
                        return Ok(GlobLookup::Unknown);
                    }
                    (GlobTarget::Enum(..), Some(VariantLookup::Named)) => {}
                    _ => return Ok(GlobLookup::Unknown),
                }
            }
        }
        Ok(found.map_or(GlobLookup::Absent, |(_, owner, binding)| {
            GlobLookup::Found(owner, binding)
        }))
    }

    fn lexical_binding<'b>(
        &'b self,
        mut scope: usize,
        name: &'b str,
        work: &mut AliasWork,
    ) -> Result<Option<(usize, &'b TypeBinding<'a>)>, AliasResolutionError> {
        loop {
            work.charge_name(name)?;
            let current = &self.scopes[scope];
            if let Some(binding) = current.bindings.get(name) {
                return Ok(Some((scope, binding)));
            }
            if current.generated_buffers.contains(name) {
                return Ok(Some((scope, &TypeBinding::RatatuiBuffer)));
            }
            if current.glob_import {
                match self.glob_binding(scope, name, false, work)? {
                    GlobLookup::Found(owner, binding) => return Ok(Some((owner, binding))),
                    GlobLookup::Unknown => return Ok(None),
                    GlobLookup::Absent => {}
                }
            }
            let Some(parent) = current.parent else {
                return Ok(None);
            };
            scope = parent;
        }
    }

    fn binding_shadows_external(
        &self,
        scope: usize,
        name: &str,
        binding: &TypeBinding<'a>,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if !matches!(
            binding,
            TypeBinding::Import(_) | TypeBinding::UnresolvedImport
        ) || !self
            .roots
            .get(name)
            .is_some_and(|root| root.may_be_ratatui())
        {
            return Ok(true);
        }
        let mut budget = 4096usize;
        if let Some(candidates) = self.scopes[scope].import_candidates.get(name) {
            for import in candidates {
                match self.explicit_type_shadow(scope, import, &mut budget, work) {
                    Ok(true) => return Ok(true),
                    Ok(false) => {}
                    Err(AliasResolutionError::WorkLimit)
                        if matches!(work, AliasWork::Unlimited) =>
                    {
                        return Ok(false);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(false)
    }

    fn external_root_visible(
        &self,
        scope: usize,
        name: &str,
        absolute: bool,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        self.external_root_visible_ignoring_globs(scope, name, absolute, false, work)
    }

    fn dependency_root_resolution(
        &self,
        name: Option<&str>,
        visible_name: &str,
        evidence: RootEvidence,
    ) -> Result<bool, AliasResolutionError> {
        let dependency = name
            .and_then(|name| self.roots.get(name))
            .copied()
            .map_or(DependencyRoot::Other, |root| {
                root.with_visible_name(visible_name)
            });
        if matches!(
            (dependency, evidence),
            (DependencyRoot::InferredRatatui, RootEvidence::ManifestOnly)
        ) {
            return Ok(false);
        }
        dependency.resolution()
    }

    fn external_root_visible_ignoring_globs(
        &self,
        scope: usize,
        name: &str,
        absolute: bool,
        ignore_globs: bool,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        self.resolve_external_root(
            scope,
            name,
            absolute,
            ignore_globs,
            RootEvidence::AllowInferred,
            work,
        )
    }

    fn resolve_external_root(
        &self,
        mut scope: usize,
        name: &str,
        absolute: bool,
        ignore_globs: bool,
        evidence: RootEvidence,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if absolute {
            let source = self.scopes[scope].source;
            let root = if self.sources[source].connected {
                self.crate_root.unwrap_or(source)
            } else {
                source
            };
            if let Some(source) = self.scopes[root].extern_roots.get(name) {
                return self.dependency_root_resolution(*source, name, evidence);
            }
            return self.dependency_root_resolution(Some(name), name, evidence);
        }
        let mut unknown_glob = false;
        let mut generated_extern = false;
        let mut glob_budget = 4096usize;
        loop {
            work.charge_name(name)?;
            let current = &self.scopes[scope];
            if let Some(source) = current.extern_roots.get(name) {
                let visible = self.dependency_root_resolution(*source, name, evidence)?;
                return if visible && unknown_glob {
                    Err(AliasResolutionError::UncertainGlobRoot)
                } else {
                    Ok(visible)
                };
            }
            if let Some(binding) = current.bindings.get(name)
                && self.binding_shadows_external(scope, name, binding, work)?
            {
                return Ok(false);
            }
            generated_extern |= current.generated_extern_roots.contains(name);
            if current.glob_import && name == "ratatui" {
                let binding = match self.glob_binding(scope, name, false, work) {
                    Err(AliasResolutionError::WorkLimit)
                        if matches!(work, AliasWork::Unlimited) =>
                    {
                        GlobLookup::Unknown
                    }
                    result => result?,
                };
                if let GlobLookup::Found(_, binding) = binding
                    && matches!(
                        binding,
                        TypeBinding::Alias(_)
                            | TypeBinding::RatatuiBuffer
                            | TypeBinding::Nominal
                            | TypeBinding::NominalEnum(_)
                            | TypeBinding::InlineModule(_)
                            | TypeBinding::FileModule(_)
                    )
                {
                    return glob_shadow(generated_extern);
                }
            }
            if current.glob_import && (!ignore_globs || generated_extern) && name != "ratatui" {
                let binding = self.root_glob_binding(scope, name, &mut glob_budget, work)?;
                match binding {
                    GlobLookup::Found(..) => return glob_shadow(generated_extern),
                    GlobLookup::Unknown if !ignore_globs => unknown_glob = true,
                    GlobLookup::Unknown => {}
                    GlobLookup::Absent => {}
                }
            }
            let Some(parent) = current.parent else {
                let visible =
                    self.resolve_external_root(scope, name, true, ignore_globs, evidence, work)?;
                return if visible && unknown_glob {
                    Err(AliasResolutionError::UncertainGlobRoot)
                } else {
                    Ok(visible)
                };
            };
            scope = parent;
        }
    }

    fn root_glob_binding<'b>(
        &'b self,
        scope: usize,
        name: &'b str,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<GlobLookup<'b, 'a>, AliasResolutionError> {
        if *budget == 0 && matches!(work, AliasWork::Unlimited) {
            return Ok(GlobLookup::Unknown);
        }
        match self.glob_binding_with_budget(scope, name, false, budget, work) {
            Err(AliasResolutionError::WorkLimit) if matches!(work, AliasWork::Unlimited) => {
                *budget = 0;
                Ok(GlobLookup::Unknown)
            }
            result => result,
        }
    }

    fn root_at(
        &self,
        source: usize,
        index: usize,
        name: &str,
    ) -> Result<bool, AliasResolutionError> {
        let scopes = &self.sources[source];
        let scope = scopes.use_enclosing[index].or_else(|| match scopes.enclosing[index] {
            Some(
                ScopePosition::Rust(scope)
                | ScopePosition::Opaque(scope)
                | ScopePosition::MatchesPattern(scope, _, _),
            ) => Some(scope),
            None => None,
        });
        let Some(scope) = scope else {
            return Ok(false);
        };
        let tokens = &self.files[source].tokens;
        let absolute = is_path_separator(tokens, index.wrapping_sub(2));
        self.external_root_visible_ignoring_globs(
            scope,
            name,
            absolute,
            false,
            &mut AliasWork::Unlimited,
        )
    }

    fn exported_path_sites(&self, source: usize) -> BTreeSet<usize> {
        let file = &self.files[source];
        let tokens = &file.tokens;
        let mut sites = BTreeSet::new();
        for range in &self.sources[source].exported_transcribers {
            let mut index = range.start;
            while index < range.end {
                let disabled = disabled_export_end(file, index, index);
                if disabled > index {
                    index = disabled;
                    continue;
                }
                if let Some(end) = self.proven_stringify_end(source, index, range.end) {
                    index = end;
                    continue;
                }
                if is_path_separator(tokens, index + 1)
                    && !is_path_separator(tokens, index.wrapping_sub(2))
                    && tokens[index].ident().is_some_and(|name| {
                        self.extern_ratatui_names.contains(name)
                            || self
                                .roots
                                .get(name)
                                .is_some_and(|root| root.may_be_ratatui())
                    })
                {
                    sites.insert(index);
                }
                index += 1;
            }
        }
        sites
    }

    fn proven_stringify_end(&self, source: usize, bang: usize, limit: usize) -> Option<usize> {
        let file = &self.files[source];
        let tokens = &file.tokens;
        if bang < 6
            || !tokens[bang].is_punct('!')
            || !tokens[bang - 1].is_ident("stringify")
            || !is_path_separator(tokens, bang - 3)
            || !is_path_separator(tokens, bang - 6)
            || !expression_path_boundary(tokens.get(bang.wrapping_sub(7)))
        {
            return None;
        }
        let root = StandardMacroRoot::from_name(tokens[bang - 4].ident()?)?;
        let scope = match self.sources[source].enclosing[bang]? {
            ScopePosition::Rust(scope)
            | ScopePosition::Opaque(scope)
            | ScopePosition::MatchesPattern(scope, _, _) => scope,
        };
        if !self
            .matches_absolute_root_visible(scope, root, &mut AliasWork::Unlimited)
            .unwrap_or(false)
        {
            return None;
        }
        macro_arm_group_end(file, bang + 1, limit)
    }

    fn alias_macro_input_is_inert(&self, source: usize, bang: usize, limit: usize) -> bool {
        if self.proven_stringify_end(source, bang, limit).is_some() {
            return true;
        }
        let tokens = &self.files[source].tokens;
        let Some(name) = bang.checked_sub(1) else {
            return false;
        };
        if is_path_separator(tokens, name.wrapping_sub(2))
            || tokens
                .get(name.wrapping_sub(1))
                .is_some_and(|token| token.is_punct('$'))
        {
            return false;
        }
        let Some(ScopePosition::Opaque(scope) | ScopePosition::Rust(scope)) =
            self.sources[source].enclosing[bang]
        else {
            return false;
        };
        tokens[name].ident().is_some_and(|ident| {
            self.forwarded_fragment_at(scope, name, ident) == Some(ForwardedFragment::Discarded)
        })
    }

    fn conditional_root_at(&self, source: usize, index: usize, name: &str) -> bool {
        if !self
            .roots
            .get(name)
            .is_some_and(|root| root.may_be_ratatui())
        {
            return false;
        }
        let Some(scope) = self.sources[source].use_enclosing[index].or_else(|| {
            self.proven_field_pattern_scope(source, index, &mut AliasWork::Unlimited)
                .ok()
                .flatten()
        }) else {
            return false;
        };
        let absolute = is_path_separator(&self.files[source].tokens, index.wrapping_sub(2));
        self.conditional_root_in_scope(scope, name, absolute)
    }

    fn conditional_root_in_scope(&self, mut scope: usize, name: &str, absolute: bool) -> bool {
        if !self
            .roots
            .get(name)
            .is_some_and(|root| root.may_be_ratatui())
        {
            return false;
        }
        if absolute {
            let source = self.scopes[scope].source;
            return self.sources[source].connected
                && self
                    .crate_root
                    .is_some_and(|root| self.scopes[root].conditional_extern_roots.contains(name));
        }
        let mut budget = 4096;
        let mut extern_only = false;
        loop {
            let current = &self.scopes[scope];
            if current.bindings.contains_key(name) {
                if current.conditional_roots.contains(name) {
                    return !extern_only;
                }
                if self
                    .local_binding_blocks_extern_self(
                        scope,
                        name,
                        &mut budget,
                        &mut AliasWork::Unlimited,
                    )
                    .unwrap_or(true)
                {
                    return false;
                }
                extern_only = true;
            }
            if current.extern_roots.contains_key(name) {
                return current.conditional_extern_roots.contains(name);
            }
            let Some(parent) = current.parent else {
                let source = current.source;
                return self.sources[source].connected
                    && self.crate_root.is_some_and(|root| {
                        self.scopes[root].conditional_extern_roots.contains(name)
                    });
            };
            scope = parent;
        }
    }

    fn local_binding_blocks_extern_self(
        &self,
        scope: usize,
        name: &str,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let current = &self.scopes[scope];
        let Some(binding) = current.bindings.get(name) else {
            return Ok(false);
        };
        if current.unknown_macro_imports.contains(name)
            || !matches!(
                binding,
                TypeBinding::Import(_) | TypeBinding::UnresolvedImport
            )
        {
            return Ok(true);
        }
        let Some(candidates) = current.import_candidates.get(name) else {
            return Ok(true);
        };
        for candidate in candidates {
            if !self.explicit_value_only(scope, candidate, budget, work)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn explicit_value_only(
        &self,
        scope: usize,
        import: &ImportPath<'a>,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if import.absolute {
            return Ok(false);
        }
        let Some((&name, prefix)) = import.segments.split_last() else {
            return Ok(false);
        };
        if prefix.is_empty() {
            return Ok(false);
        }
        *budget = budget
            .checked_sub(prefix.len() + 1)
            .ok_or(AliasResolutionError::WorkLimit)?;
        work.charge(prefix.len() + 1)?;
        let path = ImportPath {
            segments: prefix.to_vec(),
            absolute: false,
        };
        let Some(GlobTarget::Module(owner)) = self.glob_module(scope, &path, budget, work)? else {
            return Ok(false);
        };
        let target = &self.scopes[owner];
        Ok(target.local_functions.contains(name)
            && !target.bindings.contains_key(name)
            && !target.extern_roots.contains_key(name)
            && !target.unclassified_types.contains(name)
            && !target.glob_import)
    }

    fn extern_self_root(
        &self,
        mut scope: usize,
        name: &str,
        absolute: bool,
        work: &mut AliasWork,
    ) -> Result<Option<usize>, AliasResolutionError> {
        let source = self.scopes[scope].source;
        let Some(root) = self.crate_root.filter(|root| {
            source == *root || self.sources[source].connected && work.permits_file_modules()
        }) else {
            return Ok(None);
        };
        let mut budget = 4096usize;
        if absolute {
            work.charge_name(name)?;
            return Ok(self.scopes[root]
                .local_extern_aliases
                .get(name)
                .copied()
                .unwrap_or(false)
                .then_some(root));
        }
        loop {
            budget = budget
                .checked_sub(name.len().saturating_add(1))
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge_name(name)?;
            let current = &self.scopes[scope];
            if current.glob_import
                && !matches!(
                    self.glob_binding_with_budget(scope, name, false, &mut budget, work)?,
                    GlobLookup::Absent
                )
            {
                return Ok(None);
            }
            if self.local_binding_blocks_extern_self(scope, name, &mut budget, work)? {
                return Ok(None);
            }
            if let Some(known) = current.local_extern_aliases.get(name) {
                return Ok((*known).then_some(root));
            }
            let Some(parent) = current.parent else {
                return Ok(self.scopes[root]
                    .local_extern_aliases
                    .get(name)
                    .copied()
                    .unwrap_or(false)
                    .then_some(root));
            };
            scope = parent;
        }
    }

    fn super_module(
        &self,
        scope: usize,
        path: &mut VecDeque<&str>,
        work: &mut AliasWork,
    ) -> Result<Option<usize>, AliasResolutionError> {
        let mut module = self.scopes[scope].module;
        loop {
            work.charge(1)?;
            let Some(parent) = self.scopes[module].module_parent else {
                return Ok(None);
            };
            if self.scopes[module].source != self.scopes[parent].source
                && !work.permits_file_modules()
            {
                return Ok(None);
            }
            module = parent;
            if path.front() != Some(&"super") {
                return Ok(Some(module));
            }
            path.pop_front();
        }
    }

    fn resolve(
        &self,
        scope: usize,
        segments: impl IntoIterator<Item = &'a str>,
        absolute: bool,
        work: &mut AliasWork,
    ) -> Result<Option<&TypeBinding<'a>>, AliasResolutionError> {
        self.resolve_with_evidence(scope, segments, absolute, RootEvidence::AllowInferred, work)
    }

    fn resolve_with_evidence(
        &self,
        scope: usize,
        segments: impl IntoIterator<Item = &'a str>,
        absolute: bool,
        evidence: RootEvidence,
        work: &mut AliasWork,
    ) -> Result<Option<&TypeBinding<'a>>, AliasResolutionError> {
        let mut path = VecDeque::new();
        for segment in segments {
            work.charge(1)?;
            path.push_back(segment);
        }
        let mut state = Some((scope, absolute, path.len()));
        let mut current = scope;
        let mut visited = BTreeSet::new();
        loop {
            work.charge(1)?;
            let edge = state.take();
            if let Some((start, absolute, edge_len)) = edge {
                if edge_len == 3
                    && path
                        .iter()
                        .skip(1)
                        .take(2)
                        .copied()
                        .eq(["buffer", "Buffer"])
                    && self.conditional_root_in_scope(start, path[0], absolute)
                {
                    return Err(AliasResolutionError::ConditionalRoot);
                }
                if edge_len == 3
                    && path
                        .iter()
                        .skip(1)
                        .take(2)
                        .copied()
                        .eq(["buffer", "Buffer"])
                    && self
                        .resolve_external_root(start, path[0], absolute, false, evidence, work)?
                {
                    return Ok((path.len() == edge_len).then_some(&TypeBinding::RatatuiBuffer));
                }
                if absolute {
                    current = match self.extern_self_root(start, path[0], true, work)? {
                        Some(root) if edge_len > 1 => root,
                        _ => return Ok(None),
                    };
                    path.pop_front();
                    continue;
                }
            }
            let Some(name) = path.pop_front() else {
                return Ok(None);
            };
            let start = edge.map(|(scope, _, _)| scope);
            let (owner, binding) = match (start, name) {
                (Some(start), "crate") => {
                    let source = self.scopes[start].source;
                    let Some(root) = self.crate_root.filter(|root| {
                        source == *root
                            || self.sources[source].connected && work.permits_file_modules()
                    }) else {
                        return Ok(None);
                    };
                    current = root;
                    continue;
                }
                (Some(start), "self") => {
                    current = self.scopes[start].module;
                    continue;
                }
                (Some(start), "super") => {
                    let Some(module) = self.super_module(start, &mut path, work)? else {
                        return Ok(None);
                    };
                    current = module;
                    continue;
                }
                (Some(start), name) => {
                    if self.local_extern_names.contains(name)
                        && let Some(root) = self.extern_self_root(start, name, false, work)?
                    {
                        current = root;
                        continue;
                    } else if let Some((owner, binding)) =
                        self.lexical_binding(start, name, work)?
                    {
                        ((owner, name), binding)
                    } else {
                        return Ok(None);
                    }
                }
                (None, name) => {
                    work.charge_name(name)?;
                    if let Some(binding) = self.scopes[current].bindings.get(name) {
                        ((current, name), binding)
                    } else if matches!(evidence, RootEvidence::ManifestOnly) {
                        return Ok(None);
                    } else if current == self.scopes[scope].module
                        && self.scopes[current].generated_buffers.contains(name)
                    {
                        ((current, name), &TypeBinding::RatatuiBuffer)
                    } else if let GlobLookup::Found(owner, binding) =
                        self.glob_binding(current, name, true, work)?
                    {
                        ((owner, name), binding)
                    } else {
                        return Ok(None);
                    }
                }
            };
            match binding {
                TypeBinding::Import(import) => {
                    work.charge_name(owner.1)?;
                    work.charge(import.segments.len())?;
                    if !visited.insert(owner) {
                        return Ok(None);
                    }
                    for segment in import.segments.iter().rev() {
                        path.push_front(segment);
                    }
                    state = Some((owner.0, import.absolute, import.segments.len()));
                }
                _ if path.is_empty() => return Ok(Some(binding)),
                TypeBinding::NominalEnum(variants)
                    if path.len() == 1
                        && path
                            .front()
                            .is_some_and(|name| variants.named.contains(name)) =>
                {
                    return Ok(Some(&TypeBinding::Nominal));
                }
                TypeBinding::InlineModule(child) => current = *child,
                TypeBinding::FileModule(child)
                    if work.permits_file_modules()
                        && self.scopes[child.source].module_parent == Some(owner.0)
                        && self.scopes[child.source].directory == Some(child.directory)
                        && self.scopes[child.source].textual_macros.parent
                            == Some((owner.0, child.declaration)) =>
                {
                    current = child.source;
                }
                _ => return Ok(None),
            }
        }
    }

    fn binding_at(
        &self,
        source: usize,
        end: usize,
        work: &mut AliasWork,
    ) -> Result<Option<&TypeBinding<'a>>, AliasResolutionError> {
        work.charge(1)?;
        let tokens = &self.files[source].tokens;
        if tokens[end].ident().is_none() {
            return Ok(None);
        }
        let Some(position) = self.sources[source].enclosing[end] else {
            return Ok(None);
        };
        let scope = match position {
            ScopePosition::Rust(scope)
            | ScopePosition::Opaque(scope)
            | ScopePosition::MatchesPattern(scope, _, _) => scope,
        };
        let (start, absolute) = path_start(tokens, end, work)?;
        self.resolve(
            scope,
            tokens[start..=end]
                .iter()
                .step_by(3)
                .map_while(Token::ident),
            absolute,
            work,
        )
    }

    fn span_is_nominal(
        &self,
        source: usize,
        mut range: Range<usize>,
        frames: &[AliasApplication<'_>],
        current: Option<&AliasApplication<'_>>,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let file = &self.files[source];
        let tokens = &file.tokens;
        work.charge(range.len().max(1))?;
        while !range.is_empty()
            && tokens[range.start].is_punct('(')
            && file.group_ends[range.start] == Some(range.end)
        {
            range.start += 1;
            range.end -= 1;
        }
        if range.is_empty() {
            return Ok(false);
        }
        let absolute = is_path_separator(tokens, range.start);
        let mut index = range.start + 2 * usize::from(absolute);
        if tokens.get(index).and_then(Token::ident).is_none() {
            return Ok(false);
        }
        if !absolute {
            let Some(name) = tokens[index].ident() else {
                return Ok(false);
            };
            for frame in frames.iter().chain(current) {
                work.charge(1)?;
                if frame.alias.source != source {
                    continue;
                }
                work.charge(frame.alias.parameters.len().saturating_mul(2))?;
                let contains = |candidate: &Range<usize>| {
                    candidate.start <= range.start && range.end <= candidate.end
                };
                if (contains(&frame.alias.value) || frame.alias.parameters.iter().any(contains))
                    && frame.alias.type_parameter_slot(tokens, name).is_some()
                {
                    return Ok(false);
                }
            }
        }
        while index + 3 < range.end
            && is_path_separator(tokens, index + 1)
            && tokens[index + 3].ident().is_some()
        {
            index += 3;
        }
        if index + 1 != range.end {
            return Ok(false);
        }
        Ok(self
            .binding_at(source, index, work)?
            .is_some_and(TypeBinding::is_nominal))
    }

    fn conditional_parameter_resolution(
        &self,
        current: &AliasApplication<'_>,
        outer: &[AliasApplication<'_>],
        slot: usize,
        fallback: TypeSpan,
        work: &mut AliasWork,
    ) -> Result<Option<AliasProvenance>, AliasResolutionError> {
        if !current.alias.has_conditional {
            return Ok(None);
        }
        work.charge((slot + 1).saturating_mul(3))?;
        let conditional_before = current.alias.conditional[..slot].iter().any(|value| *value);
        let all_present = current
            .arguments
            .len()
            .saturating_add(current.elided_lifetimes)
            == current.alias.parameters.len();
        let uncertain = current.conditional_lifetimes
            || current.alias.opaque[..=slot].iter().any(|value| *value)
            || (conditional_before || current.alias.conditional[slot]) && !all_present;
        if !uncertain {
            return Ok(None);
        }
        if self.conditional_arguments_are_nominal(current, outer, slot, fallback, work)? {
            return Ok(Some(AliasProvenance::NonRatatuiNominal));
        }
        Err(AliasResolutionError::ConditionalParameters)
    }

    fn conditional_arguments_are_nominal(
        &self,
        current: &AliasApplication<'_>,
        outer: &[AliasApplication<'_>],
        slot: usize,
        fallback: TypeSpan,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        work.charge(slot + 1 + current.alias.parameters[slot].len())?;
        let alias_tokens = &self.files[current.alias.source].tokens;
        let default = current.alias.type_parameter_default(alias_tokens, slot);
        let mut nominal = (!current.arguments.is_empty() || default.is_some())
            && !current.alias.opaque[..=slot].iter().any(|value| *value);
        for argument in &current.arguments {
            if self.files[current.argument_source].tokens[argument.start].kind != Tok::Lifetime {
                nominal &= self.span_is_nominal(
                    current.argument_source,
                    argument.clone(),
                    outer,
                    None,
                    work,
                )?;
            }
        }
        if let Some(default) = default {
            nominal &=
                self.span_is_nominal(current.alias.source, default, outer, Some(current), work)?;
        }
        if current.alias.conditional[slot] {
            nominal &= self.span_is_nominal(fallback.source, fallback.range, outer, None, work)?;
        }
        Ok(nominal)
    }

    fn applied_alias_provenance(
        &self,
        argument_source: usize,
        alias: &TypeAlias,
        arguments: Vec<Range<usize>>,
        work: &mut AliasWork,
    ) -> Result<AliasProvenance, AliasResolutionError> {
        let mut value = TypeSpan {
            source: alias.source,
            range: alias.value.clone(),
        };
        let Some(application) =
            AliasApplication::new(self.files, alias, argument_source, arguments, work)?
        else {
            return Ok(AliasProvenance::Unknown);
        };
        let mut applications = vec![application];
        let mut uncertain_alias = alias.declaration_uncertain;
        loop {
            let file = &self.files[value.source];
            let tokens = &file.tokens;
            let span = &mut value.range;
            work.charge(span.len().max(1))?;
            while !Range::is_empty(span)
                && tokens[span.start].is_punct('(')
                && file.group_ends[span.start] == Some(span.end)
            {
                span.start += 1;
                span.end -= 1;
            }
            if Range::is_empty(span) {
                return Ok(AliasProvenance::Unknown);
            }
            if span.len() == 1 && tokens[span.start].is_ident("Self") {
                let Some(scope) =
                    self.proven_field_pattern_scope(value.source, span.start, work)?
                else {
                    return Ok(AliasProvenance::Unknown);
                };
                let Some(receiver) = self.scopes[scope].self_receiver else {
                    return Ok(AliasProvenance::Unknown);
                };
                let (start, absolute) = path_start(tokens, receiver.ident, work)?;
                let start = if absolute {
                    start.saturating_sub(2)
                } else {
                    start
                };
                let end = match receiver.arguments {
                    Some(open) => match file.group_ends[open] {
                        Some(end) => end,
                        None => return Ok(AliasProvenance::Unknown),
                    },
                    None => receiver.ident + 1,
                };
                value.range = start..end;
                continue;
            }
            let first = span.start + 2 * usize::from(is_path_separator(tokens, span.start));
            let mut end = first;
            let Some(name) = tokens.get(end).and_then(Token::ident) else {
                return Ok(AliasProvenance::Unknown);
            };
            while end + 3 < span.end
                && is_path_separator(tokens, end + 1)
                && tokens[end + 3].ident().is_some()
            {
                end += 3;
            }
            let bare_path = end + 1 == span.end;
            let parameter = if let Some(current) = applications
                .last()
                .filter(|_| bare_path && span.start == end)
            {
                work.charge(current.alias.parameters.len())?;
                let alias_tokens = &self.files[current.alias.source].tokens;
                current.alias.type_parameter_slot(alias_tokens, name)
            } else {
                None
            };
            if let Some(slot) = parameter {
                let current_index = applications.len() - 1;
                let (outer, current) = applications.split_at_mut(current_index);
                let current = &mut current[0];
                if slot >= current.available {
                    return Ok(AliasProvenance::Unknown);
                }
                let fallback = TypeSpan {
                    source: value.source,
                    range: span.clone(),
                };
                if let Some(result) =
                    self.conditional_parameter_resolution(current, outer, slot, fallback, work)?
                {
                    return Ok(stable_alias_provenance(result, uncertain_alias));
                }
                let Some(argument_slot) = slot.checked_sub(current.elided_lifetimes) else {
                    return Ok(AliasProvenance::Unknown);
                };
                if let Some(argument) = current.arguments.get(argument_slot) {
                    value = TypeSpan {
                        source: current.argument_source,
                        range: argument.clone(),
                    };
                    applications.truncate(applications.len() - 1);
                    continue;
                }
                work.charge(slot + 1 + current.alias.parameters[slot].len())?;
                let alias_tokens = &self.files[current.alias.source].tokens;
                let Some(default) = current.alias.type_parameter_default(alias_tokens, slot) else {
                    return Ok(AliasProvenance::Unknown);
                };
                value = TypeSpan {
                    source: current.alias.source,
                    range: default,
                };
                current.available = slot;
                continue;
            }
            let alias = match self.binding_at(value.source, end, work)? {
                Some(TypeBinding::RatatuiBuffer) if bare_path => {
                    return Ok(AliasProvenance::RatatuiBuffer);
                }
                Some(TypeBinding::Alias(alias)) => alias,
                Some(binding) if binding.is_nominal() => {
                    return Ok(stable_alias_provenance(
                        nominal_alias_path(tokens, end, span),
                        uncertain_alias,
                    ));
                }
                _ => return Ok(AliasProvenance::Unknown),
            };
            let Some(slots) = alias_path_arguments(tokens, end, span) else {
                return Ok(AliasProvenance::Unknown);
            };
            work.charge(applications.len())?;
            if applications.iter().any(|active| {
                active.alias.source == alias.source && active.alias.declaration == alias.declaration
            }) {
                return Ok(AliasProvenance::Unknown);
            }
            let Some(application) =
                AliasApplication::new(self.files, alias, value.source, slots, work)?
            else {
                return Ok(AliasProvenance::Unknown);
            };
            uncertain_alias |= alias.declaration_uncertain;
            value = TypeSpan {
                source: alias.source,
                range: alias.value.clone(),
            };
            applications.push(application);
        }
    }

    fn nominal_rename(&self, source: usize, index: usize, owner: &TypeAlias) -> bool {
        let file = &self.files[source];
        let tokens = &file.tokens;
        if !tokens[index].is_ident("Buffer") || is_path_separator(tokens, index.wrapping_sub(2)) {
            return false;
        }
        let next = index + 1;
        let separated = is_path_separator(tokens, next);
        let open = next + 2 * usize::from(separated);
        let mut work = AliasWork::BoundedNoFiles(ALIAS_WORK_LIMIT);
        let arguments = if tokens.get(open).is_some_and(|token| token.is_punct('<')) {
            let Some(end) = file.group_ends[open].filter(|&end| end <= owner.value.end) else {
                return false;
            };
            let Some(cost) = (end - open).checked_mul(owner.parameters.len().max(1)) else {
                return false;
            };
            if work.charge(cost).is_err()
                || tokens[open + 1..end].iter().any(|token| {
                    token
                        .ident()
                        .is_some_and(|name| owner.type_parameter_slot(tokens, name).is_some())
                })
            {
                return false;
            }
            Some(open)
        } else if separated {
            return false;
        } else {
            None
        };
        let Ok(Some(scope)) = self.proven_field_pattern_scope(source, index, &mut work) else {
            return false;
        };
        if self.scopes[scope].inherited_type_parameters == InheritedParameters::Unknown {
            return false;
        }
        let Ok(Some(TypeBinding::Alias(alias))) = self.binding_at(source, index, &mut work) else {
            return false;
        };
        matches!(
            self.alias_provenance(source, alias, arguments, &mut work),
            Ok(AliasProvenance::NonRatatuiNominal)
        )
    }

    fn may_be_ratatui_buffer(
        &self,
        source: usize,
        index: usize,
        reference: BufferReference,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let tokens = &self.files[source].tokens;
        let rust_scope = self
            .proven_field_pattern_scope(source, index, work)?
            .is_some();
        Ok(match self.binding_at(source, index, work)? {
            Some(TypeBinding::RatatuiBuffer) => true,
            Some(binding) if binding.is_nominal() && rust_scope => false,
            Some(TypeBinding::Alias(alias))
                if reference == BufferReference::FieldPattern && rust_scope =>
            {
                match self.alias_provenance(source, alias, None, work)? {
                    AliasProvenance::RatatuiBuffer => true,
                    AliasProvenance::NonRatatuiNominal => false,
                    AliasProvenance::Unknown => {
                        tokens[index].is_ident("Buffer")
                            && !is_path_separator(tokens, index.wrapping_sub(2))
                    }
                }
            }
            _ => {
                tokens[index].is_ident("Buffer")
                    && !is_path_separator(tokens, index.wrapping_sub(2))
            }
        })
    }

    fn self_is_ratatui_buffer(
        &self,
        source: usize,
        index: usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        work.charge(1)?;
        if self.conditional_macro_names.contains("matches")
            && let Some(ScopePosition::MatchesPattern(scope, origin, MatchesMacro::Prelude)) =
                self.sources[source].enclosing[index]
            && self.matches_prelude_visible(origin, work)?
            && self.textual_name_visible_unconditional(origin, index, "matches", work)?
            && self.textual_conditional(origin, index, "matches", work)?
        {
            return if self.receiver_is_ratatui_buffer(source, scope, work)? {
                Err(AliasResolutionError::ConditionalMacro)
            } else {
                Ok(false)
            };
        }
        let Some(scope) = self.proven_field_pattern_scope(source, index, work)? else {
            return Ok(false);
        };
        self.receiver_is_ratatui_buffer(source, scope, work)
    }

    fn receiver_is_ratatui_buffer(
        &self,
        source: usize,
        scope: usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let Some(receiver) = self.scopes[scope].self_receiver else {
            return Ok(false);
        };
        let binding = self.binding_at(source, receiver.ident, work)?;
        match (binding, receiver.arguments) {
            (Some(TypeBinding::RatatuiBuffer), None) => Ok(true),
            (Some(TypeBinding::Alias(alias)), arguments) => {
                self.alias_is_ratatui_buffer(source, alias, arguments, work)
            }
            _ => Ok(false),
        }
    }

    fn proven_field_pattern_scope(
        &self,
        source: usize,
        index: usize,
        work: &mut AliasWork,
    ) -> Result<Option<usize>, AliasResolutionError> {
        Ok(match self.sources[source].enclosing[index] {
            Some(ScopePosition::Rust(scope)) => Some(scope),
            Some(ScopePosition::MatchesPattern(scope, origin, MatchesMacro::Absolute(root)))
                if self.matches_absolute_root_visible(origin, root, work)? =>
            {
                Some(scope)
            }
            Some(ScopePosition::MatchesPattern(scope, origin, MatchesMacro::Prelude))
                if self.matches_prelude_visible(origin, work)?
                    && (!self.conditional_macro_names.contains("matches")
                        || !self.textual_conditional(origin, index, "matches", work)?) =>
            {
                Some(scope)
            }
            Some(ScopePosition::MatchesPattern(
                scope,
                origin,
                MatchesMacro::Relative(root, start),
            )) if self.matches_relative_standard_or_local(origin, root, start, work)? => {
                Some(scope)
            }
            Some(ScopePosition::MatchesPattern(scope, origin, MatchesMacro::Named(name)))
                if self.matches_named_visible(origin, name, work)? =>
            {
                Some(scope)
            }
            Some(ScopePosition::MatchesPattern(
                scope,
                origin,
                MatchesMacro::Qualified(start, name, absolute),
            )) if self.matches_qualified_visible(origin, start, name, absolute, work)? => {
                Some(scope)
            }
            _ => None,
        })
    }

    fn private_macro_visible(
        &self,
        mut requester: usize,
        owner: usize,
        budget: &mut usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if !self.sources[self.scopes[owner].source].connected {
            return Ok(true);
        }
        loop {
            *budget = budget
                .checked_sub(1)
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge(1)?;
            let module = &self.scopes[requester];
            if requester == owner || !self.sources[module.source].connected {
                return Ok(true);
            }
            let Some(parent) = module.module_parent else {
                return Ok(Some(requester) != self.crate_root);
            };
            requester = parent;
        }
    }

    fn macro_glob_lookup(
        &self,
        scope: usize,
        requester: usize,
        name: &str,
        budget: &mut usize,
        work: &mut AliasWork,
        lookup: MacroLookup,
    ) -> Result<MacroGlobLookup, AliasResolutionError> {
        let qualified = lookup != MacroLookup::Unqualified;
        let mut pending = vec![MacroGlobVisit::Enter(scope, qualified, false)];
        let mut active = BTreeSet::new();
        let mut complete = BTreeSet::new();
        let mut standard = false;
        while let Some(event) = pending.pop() {
            *budget = budget
                .checked_sub(name.len() + 1)
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge_name(name)?;
            let (current, export, tainted) = match event {
                MacroGlobVisit::Exit(current, export, tainted) => {
                    active.remove(&(current, export, tainted));
                    complete.insert((current, export, tainted));
                    continue;
                }
                MacroGlobVisit::Enter(current, export, tainted) => (current, export, tainted),
            };
            if complete.contains(&(current, export, tainted)) {
                continue;
            }
            if !active.insert((current, export, tainted)) {
                return Ok(MacroGlobLookup::Unknown);
            }
            pending.push(MacroGlobVisit::Exit(current, export, tainted));
            let entry = &self.scopes[current];
            let mut private_visibility = None;
            let mut private_visible = |budget: &mut usize, work: &mut AliasWork| {
                if let Some(visible) = private_visibility {
                    return Ok(visible);
                }
                let visible = self.private_macro_visible(requester, entry.module, budget, work)?;
                private_visibility = Some(visible);
                Ok(visible)
            };
            if Some(current) == self.crate_root && entry.potential_macro_exports.contains(name) {
                return Ok(MacroGlobLookup::Unknown);
            }
            let mut hidden_unclassified_import = tainted;
            if current != scope || qualified {
                let standard_visibility = if lookup == MacroLookup::QualifiedInclude {
                    &entry.standard_include_visibility
                } else {
                    &entry.standard_matches_visibility
                };
                if let Some(visibility) = standard_visibility.get(name) {
                    match visibility {
                        Some(false) if !private_visible(budget, work)? => continue,
                        None => return Ok(MacroGlobLookup::Unknown),
                        _ if tainted => return Ok(MacroGlobLookup::Unknown),
                        _ => standard = true,
                    }
                    continue;
                }
                match entry.macro_import_visibility.get(name) {
                    Some(Some(false)) if !private_visible(budget, work)? => {
                        hidden_unclassified_import = true;
                    }
                    Some(_) => return Ok(MacroGlobLookup::Unknown),
                    None => {}
                }
            }
            if entry.glob_paths.unknown {
                return Ok(MacroGlobLookup::Unknown);
            }
            for glob in &entry.glob_paths.known {
                *budget = budget
                    .checked_sub(1)
                    .ok_or(AliasResolutionError::WorkLimit)?;
                work.charge(1)?;
                if export && glob.public == Some(false) && !private_visible(budget, work)? {
                    continue;
                }
                match self.glob_module(current, &glob.path, budget, work)? {
                    Some(GlobTarget::Module(target)) => {
                        pending.push(MacroGlobVisit::Enter(
                            target,
                            true,
                            hidden_unclassified_import,
                        ));
                    }
                    Some(GlobTarget::Enum(..)) => {}
                    None => return Ok(MacroGlobLookup::Unknown),
                }
            }
        }
        Ok(if standard {
            MacroGlobLookup::Standard
        } else {
            MacroGlobLookup::Absent
        })
    }

    fn include_name_visible(
        &self,
        mut scope: usize,
        invocation: usize,
        name: &str,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if !self.textual_name_visible(scope, invocation, name, work)? {
            return Ok(false);
        }
        let requester = self.scopes[scope].module;
        let mut glob_budget = 4096usize;
        loop {
            work.charge_name(name)?;
            let current = &self.scopes[scope];
            if let Some(&(root, absolute)) = current.aliased_include_imports.get(name) {
                return self.matches_aliased_root_visible(scope, root, absolute, work);
            }
            match current
                .named_include_imports
                .get(name)
                .copied()
                .unwrap_or_default()
            {
                MatchesImport::Standard(root) => {
                    return self.matches_absolute_root_visible(scope, root, work);
                }
                MatchesImport::RelativeStandard(root) => {
                    return self.matches_standard_root_visible(scope, root, work);
                }
                MatchesImport::Unknown => return Ok(false),
                MatchesImport::Absent if current.glob_import => {
                    match self.macro_glob_lookup(
                        scope,
                        requester,
                        name,
                        &mut glob_budget,
                        work,
                        MacroLookup::Unqualified,
                    )? {
                        MacroGlobLookup::Absent => {}
                        MacroGlobLookup::Standard | MacroGlobLookup::Unknown => {
                            return Ok(false);
                        }
                    }
                }
                MatchesImport::Absent => {}
            }
            let Some(parent) = current.parent else {
                return Ok(name == "include" && !self.unknown_macro_prelude);
            };
            scope = parent;
        }
    }

    fn forwarded_fragment_at(
        &self,
        mut scope: usize,
        mut cutoff: usize,
        name: &str,
    ) -> Option<ForwardedFragment> {
        let mut budget = 4096usize;
        loop {
            budget = budget.checked_sub(name.len().saturating_add(1))?;
            let current = &self.scopes[scope];
            let event = current.macro_forwarders.get(name).and_then(|events| {
                events
                    .partition_point(|(at, _)| *at < cutoff)
                    .checked_sub(1)
                    .map(|index| events[index])
            });
            if current
                .textual_macros
                .unknown_at
                .is_some_and(|at| at < cutoff)
            {
                return Some(ForwardedFragment::Other);
            }
            if let Some((_, fragment)) = event {
                return Some(fragment);
            }
            let Some((parent, entered)) = current.textual_macros.parent else {
                return Some(ForwardedFragment::Other);
            };
            scope = parent;
            cutoff = entered;
        }
    }

    fn matches_named_visible(
        &self,
        mut scope: usize,
        name: usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let invocation_scope = scope;
        let requester = self.scopes[scope].module;
        let invocation = name;
        let source = self.scopes[scope].source;
        let Some(name) = self.files[source].tokens.get(name).and_then(Token::ident) else {
            return Ok(false);
        };
        let mut glob_budget = 4096usize;
        loop {
            work.charge_name(name)?;
            let current = &self.scopes[scope];
            if let Some(&(root, absolute)) = current.aliased_matches_imports.get(name) {
                return Ok(
                    self.matches_aliased_root_visible(scope, root, absolute, work)?
                        && self.textual_name_visible(invocation_scope, invocation, name, work)?,
                );
            }
            match current
                .named_matches_imports
                .get(name)
                .copied()
                .unwrap_or_default()
            {
                MatchesImport::Standard(root) => {
                    return Ok(self.matches_absolute_root_visible(scope, root, work)?
                        && self.textual_name_visible(invocation_scope, invocation, name, work)?);
                }
                MatchesImport::RelativeStandard(root) => {
                    return Ok(self.matches_standard_root_visible(scope, root, work)?
                        && self.textual_name_visible(invocation_scope, invocation, name, work)?);
                }
                MatchesImport::Unknown => return Ok(false),
                MatchesImport::Absent if current.glob_import => {
                    match self.macro_glob_lookup(
                        scope,
                        requester,
                        name,
                        &mut glob_budget,
                        work,
                        MacroLookup::Unqualified,
                    )? {
                        MacroGlobLookup::Absent => {}
                        MacroGlobLookup::Standard => {
                            return self.textual_name_visible(
                                invocation_scope,
                                invocation,
                                name,
                                work,
                            );
                        }
                        MacroGlobLookup::Unknown => return Ok(false),
                    }
                }
                MatchesImport::Absent => {}
            }
            let Some(parent) = current.parent else {
                return Ok(false);
            };
            scope = parent;
        }
    }

    fn textual_name_visible(
        &self,
        scope: usize,
        cutoff: usize,
        name: &str,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        Ok(
            self.textual_name_visible_unconditional(scope, cutoff, name, work)?
                && (!self.conditional_macro_names.contains(name)
                    || !self.textual_conditional(scope, cutoff, name, work)?),
        )
    }

    fn textual_name_visible_unconditional(
        &self,
        mut scope: usize,
        mut cutoff: usize,
        name: &str,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        loop {
            work.charge_name(name)?;
            let current = &self.scopes[scope].textual_macros;
            if name == "matches" && !self.standard_matches_visible(scope, cutoff, work)? {
                return Ok(false);
            }
            if current
                .first_names
                .get(name)
                .is_some_and(|first| *first < cutoff)
                || current.unknown_at.is_some_and(|first| first < cutoff)
            {
                return Ok(false);
            }
            let Some((parent, entered)) = current.parent else {
                return Ok(true);
            };
            scope = parent;
            cutoff = entered;
        }
    }

    fn textual_conditional(
        &self,
        mut scope: usize,
        mut cutoff: usize,
        name: &str,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        loop {
            work.charge_name(name)?;
            let current = &self.scopes[scope].textual_macros;
            if current
                .conditional_names
                .get(name)
                .is_some_and(|first| *first < cutoff)
            {
                return Ok(true);
            }
            let Some((parent, entered)) = current.parent else {
                return Ok(false);
            };
            scope = parent;
            cutoff = entered;
        }
    }

    fn standard_matches_visible(
        &self,
        scope: usize,
        cutoff: usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        for &(position, root) in &self.scopes[scope].textual_macros.standard_matches {
            work.charge(1)?;
            if position < cutoff && !self.matches_absolute_root_visible(scope, root, work)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn matches_prelude_visible(
        &self,
        mut scope: usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let requester = self.scopes[scope].module;
        let mut glob_budget = 4096usize;
        loop {
            work.charge(1)?;
            let current = &self.scopes[scope];
            if let Some(&(root, absolute)) = current.aliased_matches_imports.get("matches") {
                return self.matches_aliased_root_visible(scope, root, absolute, work);
            }
            match current.matches_imported {
                MatchesImport::Standard(root) => {
                    return self.matches_absolute_root_visible(scope, root, work);
                }
                MatchesImport::RelativeStandard(root) => {
                    return self.matches_standard_root_visible(scope, root, work);
                }
                MatchesImport::Unknown => return Ok(false),
                MatchesImport::Absent if current.glob_import => match self.macro_glob_lookup(
                    scope,
                    requester,
                    "matches",
                    &mut glob_budget,
                    work,
                    MacroLookup::Unqualified,
                )? {
                    MacroGlobLookup::Absent => {}
                    MacroGlobLookup::Standard => return Ok(true),
                    MacroGlobLookup::Unknown => return Ok(false),
                },
                MatchesImport::Absent => {}
            }
            let Some(parent) = current.parent else {
                return Ok(!self.unknown_macro_prelude);
            };
            scope = parent;
        }
    }

    fn matches_relative_standard_or_local(
        &self,
        scope: usize,
        root: StandardMacroRoot,
        start: usize,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        if self.matches_standard_root_visible(scope, root, work)? {
            return Ok(true);
        }
        self.standard_local_qualified_bounded(
            scope,
            start,
            start + 3,
            MacroLookup::QualifiedMatches,
            work,
        )
    }

    fn matches_qualified_visible(
        &self,
        scope: usize,
        start: usize,
        terminal: usize,
        absolute: bool,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let file = &self.files[self.scopes[scope].source];
        if terminal == start + 3
            && file.tokens[terminal].is_ident("matches")
            && self.matches_aliased_root_at(scope, start, absolute, work)?
        {
            return Ok(true);
        }
        if absolute {
            return Ok(false);
        }
        self.standard_local_qualified_bounded(
            scope,
            start,
            terminal,
            MacroLookup::QualifiedMatches,
            work,
        )
    }

    fn standard_local_qualified_bounded(
        &self,
        scope: usize,
        start: usize,
        terminal: usize,
        lookup: MacroLookup,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let mut bounded = AliasWork::Limited(4096);
        let result = self.standard_local_qualified(scope, start, terminal, lookup, &mut bounded);
        if let AliasWork::Limited(remaining) = bounded {
            work.charge(4096 - remaining)?;
        }
        result
    }

    fn standard_local_qualified(
        &self,
        scope: usize,
        start: usize,
        terminal: usize,
        lookup: MacroLookup,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let file = &self.files[self.scopes[scope].source];
        let requester = self.scopes[scope].module;
        let mut current = scope;
        let mut first = true;
        let mut prefix = true;
        let mut budget = 4096usize;
        for index in (start..terminal).step_by(3) {
            let Some(name) = file.tokens[index].ident() else {
                return Ok(false);
            };
            budget = budget
                .checked_sub(name.len() + 1)
                .ok_or(AliasResolutionError::WorkLimit)?;
            work.charge_name(name)?;
            if first && file.tokens[index].is_keyword("crate") {
                let Some(root) = self
                    .crate_root
                    .filter(|_| self.sources[self.scopes[scope].source].connected)
                else {
                    return Ok(false);
                };
                current = root;
            } else if first && file.tokens[index].is_keyword("self") {
                current = self.scopes[current].module;
            } else if prefix && file.tokens[index].is_keyword("super") {
                let Some(parent) = self.super_module(current, &mut VecDeque::new(), work)? else {
                    return Ok(false);
                };
                current = parent;
            } else {
                prefix = false;
                let Some((owner, binding)) =
                    self.glob_module_binding(current, name, first, None, &mut budget, work)?
                else {
                    return Ok(false);
                };
                let entry = &self.scopes[owner];
                if entry.conditional_roots.contains(name)
                    || entry.uncertain_visibility.contains(name)
                    || !entry.public_bindings.contains(name)
                        && !self.private_macro_visible(
                            requester,
                            entry.module,
                            &mut budget,
                            work,
                        )?
                {
                    return Ok(false);
                }
                match binding {
                    TypeBinding::InlineModule(child) => current = *child,
                    TypeBinding::FileModule(child)
                        if work.permits_file_modules()
                            && self.scopes[child.source].module_parent == Some(owner)
                            && self.scopes[child.source].directory == Some(child.directory)
                            && self.scopes[child.source].textual_macros.parent
                                == Some((owner, child.declaration)) =>
                    {
                        current = child.source;
                    }
                    _ => return Ok(false),
                }
            }
            first = false;
        }
        let Some(name) = file.tokens[terminal].ident() else {
            return Ok(false);
        };
        Ok(matches!(
            self.macro_glob_lookup(current, requester, name, &mut budget, work, lookup)?,
            MacroGlobLookup::Standard
        ))
    }

    fn matches_aliased_root_at(
        &self,
        scope: usize,
        token: usize,
        absolute: bool,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let source = self.scopes[scope].source;
        let Some(name) = self.files[source].tokens[token].ident() else {
            return Ok(false);
        };
        self.matches_aliased_root_visible(scope, name, absolute, work)
    }

    fn matches_aliased_root_visible(
        &self,
        scope: usize,
        name: &str,
        absolute: bool,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        let mut bounded = AliasWork::Limited(4096);
        let result = self.matches_aliased_root_bounded(
            scope,
            name,
            absolute,
            &mut bounded,
            &mut |_, _, _| Ok(()),
        );
        if let AliasWork::Limited(remaining) = bounded {
            work.charge(4096 - remaining)?;
        }
        result
    }

    fn matches_aliased_root_bounded(
        &self,
        mut scope: usize,
        mut name: &'a str,
        absolute: bool,
        work: &mut AliasWork,
        visit: &mut impl FnMut(usize, &str, &mut AliasWork) -> Result<(), AliasResolutionError>,
    ) -> Result<bool, AliasResolutionError> {
        let source = self.scopes[scope].source;
        if absolute {
            return self.matches_extern_alias_visible(source, scope, name, work);
        }
        let mut glob_budget = 4096usize;
        let mut visited = BTreeSet::new();
        loop {
            work.charge_name(name)?;
            if !visited.insert((scope, name)) {
                return Ok(false);
            }
            visit(scope, name, work)?;
            let current = &self.scopes[scope];
            if current.conditional_roots.contains(name) {
                return Ok(false);
            }
            if let Some(binding) = current.bindings.get(name) {
                let TypeBinding::Import(import) = binding else {
                    return Ok(false);
                };
                let [original] = import.segments.as_slice() else {
                    return Ok(false);
                };
                if let Some(root) = StandardMacroRoot::from_name(original) {
                    return self.standard_root_import_visible(
                        scope,
                        root,
                        import.absolute,
                        work,
                        visit,
                    );
                }
                if import.absolute {
                    return self.matches_extern_alias_visible(source, scope, original, work);
                }
                name = original;
                continue;
            }
            if let Some(root) = current.standard_extern_aliases.get(name) {
                let Some(root) = root else {
                    return Ok(false);
                };
                return self.matches_absolute_root_visible(scope, *root, work);
            }
            if current.glob_import
                && !matches!(
                    self.glob_binding_visiting(scope, name, false, &mut glob_budget, work, visit)?,
                    GlobLookup::Absent
                )
            {
                return Ok(false);
            }
            let Some(parent) = current.parent else {
                return self.matches_extern_alias_visible(source, scope, name, work);
            };
            scope = parent;
        }
    }

    fn matches_extern_alias_visible(
        &self,
        source: usize,
        scope: usize,
        name: &str,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        work.charge_name(name)?;
        let Some(crate_root) = self.crate_root.filter(|_| self.sources[source].connected) else {
            return Ok(false);
        };
        let Some(Some(root)) = self.scopes[crate_root].standard_extern_aliases.get(name) else {
            return Ok(false);
        };
        self.matches_absolute_root_visible(scope, *root, work)
    }

    fn matches_standard_root_visible(
        &self,
        scope: usize,
        root: StandardMacroRoot,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        self.matches_standard_root_visiting(scope, root, work, &mut |_, _, _| Ok(()))
    }

    fn matches_standard_root_visiting(
        &self,
        mut scope: usize,
        root: StandardMacroRoot,
        work: &mut AliasWork,
        visit: &mut impl FnMut(usize, &str, &mut AliasWork) -> Result<(), AliasResolutionError>,
    ) -> Result<bool, AliasResolutionError> {
        let name = root.name();
        let mut glob_budget = 4096usize;
        loop {
            work.charge_name(name)?;
            visit(scope, name, work)?;
            let current = &self.scopes[scope];
            if current.bindings.contains_key(name) {
                return Ok(false);
            }
            if let Some(standard) = current.extern_macro_roots[root as usize] {
                return Ok(standard);
            }
            if current.glob_import
                && !matches!(
                    self.glob_binding_visiting(scope, name, false, &mut glob_budget, work, visit)?,
                    GlobLookup::Absent
                )
            {
                return Ok(false);
            }
            let Some(parent) = current.parent else {
                return self.matches_absolute_root_visible(scope, root, work);
            };
            scope = parent;
        }
    }

    fn matches_absolute_root_visible(
        &self,
        scope: usize,
        root: StandardMacroRoot,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        work.charge_name(root.name())?;
        let source = self.scopes[scope].source;
        let crate_root = self.sources[source]
            .connected
            .then_some(self.crate_root)
            .flatten();
        Ok(crate_root.is_some_and(|root_scope| {
            self.scopes[root_scope].extern_macro_roots[root as usize].unwrap_or(true)
        }))
    }

    fn alias_is_ratatui_buffer(
        &self,
        source: usize,
        alias: &TypeAlias,
        start: Option<usize>,
        work: &mut AliasWork,
    ) -> Result<bool, AliasResolutionError> {
        Ok(self.alias_provenance(source, alias, start, work)? == AliasProvenance::RatatuiBuffer)
    }

    fn alias_provenance(
        &self,
        source: usize,
        alias: &TypeAlias,
        start: Option<usize>,
        work: &mut AliasWork,
    ) -> Result<AliasProvenance, AliasResolutionError> {
        let file = &self.files[source];
        let slots = if let Some(start) = start {
            let Some(end) = file.group_ends[start] else {
                return Ok(AliasProvenance::Unknown);
            };
            work.charge(end - start)?;
            let Some((slots, _)) = generic_slots(&file.tokens[..end], start) else {
                return Ok(AliasProvenance::Unknown);
            };
            slots
        } else {
            Vec::new()
        };
        self.applied_alias_provenance(source, alias, slots, work)
    }

    fn direct_import_is_ratatui(
        &self,
        scope: usize,
        leaf: &PathLeaf<'_>,
    ) -> Result<bool, AliasResolutionError> {
        let Some(root) = leaf.segments.first() else {
            return Ok(false);
        };
        if leaf.segments.len() == 1
            && !leaf.absolute
            && matches!(self.scopes[scope].bindings.get(root), Some(TypeBinding::Import(import)) if import.segments == leaf.segments && import.absolute == leaf.absolute)
        {
            if let Some(parent) = self.scopes[scope].parent {
                return self.external_root_visible_ignoring_globs(
                    parent,
                    root,
                    false,
                    true,
                    &mut AliasWork::Unlimited,
                );
            }
            return self.external_root_visible_ignoring_globs(
                scope,
                root,
                true,
                true,
                &mut AliasWork::Unlimited,
            );
        }
        self.external_root_visible_ignoring_globs(
            scope,
            root,
            leaf.absolute,
            true,
            &mut AliasWork::Unlimited,
        )
    }

    fn ambiguous_import_violation(
        &self,
        source: usize,
        leaf: &PathLeaf<'_>,
        error: AliasResolutionError,
    ) -> Option<(usize, Violation)> {
        let rest = leaf.segments.get(1..).unwrap_or_default();
        if RATATUI_ALLOWED
            .iter()
            .any(|prefix| rest.starts_with(prefix))
            && !(rest == ["buffer", "Buffer"] && leaf.rename.is_some())
        {
            return None;
        }
        let file = &self.files[source];
        let message = if matches!(error, AliasResolutionError::UncertainGeneratedExternRoot) {
            "C1: macro-generated extern binding leaves ratatui root provenance uncertain"
        } else {
            "C1: target-dependent Cargo alias leaves ratatui root provenance uncertain"
        };
        Some((
            leaf.terminal,
            Violation::at_line(
                CiStep::Screen,
                file.path,
                file.tokens[leaf.root].line,
                message,
            ),
        ))
    }

    fn direct_import_violations(&self, source: usize) -> Vec<(usize, Violation)> {
        let file = &self.files[source];
        let mut violations = Vec::new();
        for scope in self.source_scopes(source) {
            for leaf in &self.scopes[scope].imports {
                let conditional = leaf
                    .segments
                    .first()
                    .is_some_and(|root| self.conditional_root_in_scope(scope, root, leaf.absolute));
                let rest = leaf.segments.get(1..).unwrap_or_default();
                if conditional
                    && (!RATATUI_ALLOWED
                        .iter()
                        .any(|prefix| rest.starts_with(prefix))
                        || rest == ["buffer", "Buffer"] && leaf.rename.is_some())
                {
                    violations.push((
                        leaf.root,
                        Violation::at_line(
                            CiStep::Screen,
                            file.path,
                            file.tokens[leaf.root].line,
                            "C1: conditional declaration leaves ratatui root provenance uncertain",
                        ),
                    ));
                }
                if conditional {
                    continue;
                }
                match self.direct_import_is_ratatui(scope, leaf) {
                    Err(
                        error @ (AliasResolutionError::AmbiguousCargoRoot
                        | AliasResolutionError::UncertainGeneratedExternRoot),
                    ) => {
                        violations.extend(self.ambiguous_import_violation(source, leaf, error));
                        continue;
                    }
                    Ok(true) => {}
                    _ => continue,
                }
                if rest == ["buffer", "Buffer"]
                    && let Some((_, line)) = leaf.rename
                {
                    violations.push((
                        leaf.terminal,
                        Violation::at_line(CiStep::Screen, file.path, line, BUFFER_RENAME),
                    ));
                }
                if !RATATUI_ALLOWED
                    .iter()
                    .any(|prefix| rest.starts_with(prefix))
                {
                    violations.push((leaf.terminal, Violation::at_line(CiStep::Screen, file.path, file.tokens[leaf.root].line,
                        format!("C1: imports {}; jackin-tui may import only Frame, Rect, Buffer and crossterm::event from ratatui", leaf.segments.join("::")))));
                }
            }
        }
        violations
    }

    fn renamed_imports(&self, source: usize) -> Vec<(usize, Violation)> {
        let path = self.files[source].path;
        self.source_scopes(source)
            .flat_map(|scope| {
                self.scopes[scope]
                    .renamed
                    .iter()
                    .filter_map(move |&(name, line, token)| {
                        if self.scopes[scope].imports.iter().any(|leaf| {
                            leaf.rename.is_some_and(|(renamed, _)| renamed == name)
                                && leaf
                                    .segments
                                    .get(1..)
                                    .is_some_and(|rest| rest == ["buffer", "Buffer"])
                                && matches!(self.direct_import_is_ratatui(scope, leaf), Ok(true) | Err(AliasResolutionError::AmbiguousCargoRoot | AliasResolutionError::UncertainGeneratedExternRoot))
                        }) {
                            return None;
                        }
                        let message = match self.resolve(scope, [name], false, &mut AliasWork::Unlimited) {
                            Ok(Some(TypeBinding::RatatuiBuffer)) => BUFFER_RENAME,
                            Err(AliasResolutionError::AmbiguousCargoRoot) => "C1: target-dependent Cargo alias leaves ratatui root provenance uncertain",
                            _ => return None,
                        };
                        Some((token, Violation::at_line(CiStep::Screen, path, line, message)))
                    })
            })
            .collect()
    }
}

fn include_occurrence(
    pair: (usize, usize),
    scope: usize,
    bang: usize,
) -> (usize, usize, usize, usize) {
    (pair.1, pair.0, scope, bang - 1)
}

fn path_start(
    tokens: &[Token],
    end: usize,
    work: &mut AliasWork,
) -> Result<(usize, bool), AliasResolutionError> {
    let mut start = end;
    while is_path_separator(tokens, start.wrapping_sub(2)) {
        work.charge(1)?;
        let preceding = start.checked_sub(3).and_then(|at| tokens.get(at));
        if preceding.is_none_or(|token| {
            token.ident().is_none()
                || KEYWORDS_BEFORE_PATH
                    .iter()
                    .any(|keyword| token.is_keyword(keyword))
        }) {
            return Ok((start, true));
        }
        start -= 3;
    }
    Ok((start, false))
}

struct FieldPatternIndex<'a> {
    ends: &'a [Option<usize>],
    excluded: Vec<bool>,
    fields: Vec<bool>,
    type_prefixes: Vec<bool>,
}

impl<'a> FieldPatternIndex<'a> {
    fn new(file: &'a ScreenFile<'_>) -> Self {
        let tokens = &file.tokens;
        let ends = &file.group_ends;
        let excluded = field_pattern_exclusions(file);
        let fields = field_prefixes(tokens, ends);
        let type_prefixes = pattern_type_prefixes(tokens);
        Self {
            ends,
            excluded,
            fields,
            type_prefixes,
        }
    }

    fn is_field_pattern(&self, tokens: &[Token], index: usize, open: usize) -> bool {
        tokens.get(open).is_some_and(|t| t.is_punct('{'))
            && !self.excluded[index]
            && self.fields[open + 1]
            && (!self.type_prefixes[index]
                || self.ends[open]
                    .and_then(|end| tokens.get(end))
                    .is_some_and(|t| t.is_ident("in")))
    }
}

fn buffer_pattern_matches(
    source: usize,
    index: usize,
    types: &TypeScopes<'_>,
    patterns: &FieldPatternIndex<'_>,
    work_limit: usize,
) -> Result<bool, AliasResolutionError> {
    let tokens = &types.files[source].tokens;
    let mut work = AliasWork::Limited(work_limit);
    if tokens.get(index + 1).is_some_and(|t| t.is_punct('{')) {
        if !patterns.is_field_pattern(tokens, index, index + 1) {
            return Ok(false);
        }
        if tokens[index].is_ident("Self") && !is_path_separator(tokens, index.wrapping_sub(2)) {
            return types.self_is_ratatui_buffer(source, index, &mut work);
        }
        return types.may_be_ratatui_buffer(
            source,
            index,
            BufferReference::FieldPattern,
            &mut work,
        );
    }
    let start = index + 3;
    if !is_path_separator(tokens, index + 1) || !tokens.get(start).is_some_and(|t| t.is_punct('<'))
    {
        return Ok(false);
    }
    let Some(open) = patterns.ends[start] else {
        return Ok(false);
    };
    if !patterns.is_field_pattern(tokens, index, open) {
        return Ok(false);
    }
    if open == start + 2
        && tokens[index].is_ident("Self")
        && !is_path_separator(tokens, index.wrapping_sub(2))
    {
        return types.self_is_ratatui_buffer(source, index, &mut work);
    }
    match types.binding_at(source, index, &mut work)? {
        Some(TypeBinding::Alias(alias)) => {
            types.alias_is_ratatui_buffer(source, alias, Some(start), &mut work)
        }
        Some(TypeBinding::RatatuiBuffer) => Ok(open == start + 2),
        _ => Ok(false),
    }
}

fn pattern_violations(
    source: usize,
    aliases: &TypeScopes<'_>,
    work_limit: usize,
) -> Vec<(usize, Violation)> {
    let file = &aliases.files[source];
    let tokens = &file.tokens;
    let patterns = FieldPatternIndex::new(file);
    (1..tokens.len())
        .filter_map(|index| {
            let message = match buffer_pattern_matches(source, index, aliases, &patterns, work_limit) {
                Ok(true) => "C1: destructures a ratatui Buffer; its cells are public fields, and jackin-tui draws nothing",
                Ok(false) => return None,
                Err(AliasResolutionError::WorkLimit) => "C1: Screen alias resolution exceeded its work limit for this pattern",
                Err(AliasResolutionError::ConditionalParameters) => "C1: conditional alias parameters leave Buffer provenance unresolved for this pattern",
                Err(AliasResolutionError::ConditionalRoot) => "C1: conditional declaration leaves ratatui root provenance uncertain",
                Err(AliasResolutionError::UncertainGlobRoot | AliasResolutionError::UncertainGeneratedExternRoot) => "C1: wildcard import leaves ratatui root provenance uncertain",
                Err(AliasResolutionError::UncertainExportRoot) => "C1: exported macro invocation leaves ratatui root provenance uncertain",
                Err(AliasResolutionError::AmbiguousCargoRoot) => "C1: target-dependent Cargo alias leaves ratatui root provenance uncertain",
                Err(AliasResolutionError::ConditionalMacro) => "C1: conditional macro shadow leaves matches provenance uncertain",
            };
            Some((index, Violation::at_line(CiStep::Screen, file.path, tokens[index].line, message)))
        })
        .collect()
}

fn field_pattern_exclusions(file: &ScreenFile<'_>) -> Vec<bool> {
    let tokens = &file.tokens;
    let ends = &file.group_ends;
    let mut test_ends = vec![0; tokens.len()];
    for index in 0..tokens.len() {
        if let Some(test) =
            cfg_test_bounds(tokens, index, |open| ends[open].unwrap_or(tokens.len()))
        {
            test_ends[test.start] = test_ends[test.start].max(test.end);
        }
    }
    let mut excluded = Vec::with_capacity(tokens.len());
    let mut test_end = 0;
    let mut braces = Vec::new();
    let enum_bodies = enum_body_starts(file);
    for (index, token) in tokens.iter().enumerate() {
        test_end = test_end.max(test_ends[index]);
        excluded.push(index < test_end || braces.last().copied().unwrap_or(false));
        if token.is_punct('{') {
            braces.push(enum_bodies[index]);
        } else if token.is_punct('}') {
            braces.truncate(braces.len().saturating_sub(1));
        }
    }
    excluded
}

fn header_body_starts(tokens: &[Token], ends: &[Option<usize>]) -> Vec<Option<usize>> {
    let mut where_bodies = vec![None; tokens.len() + 1];
    for index in (0..tokens.len()).rev() {
        let token = &tokens[index];
        where_bodies[index] = match token.kind {
            Tok::Punct('{')
                if index
                    .checked_sub(1)
                    .and_then(|bang| opaque_group_open(tokens, bang))
                    != Some(index) =>
            {
                Some(index)
            }
            Tok::Punct(';' | '}' | ')' | ']') => None,
            Tok::Punct('{' | '<' | '(' | '[') => ends[index].and_then(|end| where_bodies[end]),
            _ => where_bodies[index + 1],
        };
    }
    where_bodies
}

fn enum_body_starts(file: &ScreenFile<'_>) -> Vec<bool> {
    let tokens = &file.tokens;
    let mut bodies = vec![false; tokens.len()];
    for (index, token) in tokens.iter().enumerate() {
        if token.is_ident("enum")
            && let Some(body) =
                enum_body_after_name(tokens, &file.group_ends, &file.header_bodies, index)
        {
            bodies[body] = true;
        }
    }
    bodies
}

fn enum_body_after_name(
    tokens: &[Token],
    ends: &[Option<usize>],
    where_bodies: &[Option<usize>],
    declaration: usize,
) -> Option<usize> {
    tokens.get(declaration + 1)?.ident()?;
    let after_name = declaration + 2;
    let boundary = if tokens.get(after_name)?.is_punct('<') {
        ends[after_name]?
    } else {
        after_name
    };
    let token = tokens.get(boundary)?;
    if token.is_ident("where") {
        where_bodies[boundary + 1]
    } else {
        token.is_punct('{').then_some(boundary)
    }
}

fn field_prefixes(tokens: &[Token], ends: &[Option<usize>]) -> Vec<bool> {
    let mut fields = vec![false; tokens.len() + 1];
    for index in (0..tokens.len()).rev() {
        let token = &tokens[index];
        let next = tokens.get(index + 1);
        fields[index] = if token.is_punct('#') && next.is_some_and(|t| t.is_punct('[')) {
            ends[index + 1].is_some_and(|end| fields[end])
        } else if token.is_ident("ref") || token.is_ident("mut") {
            fields[index + 1]
        } else {
            (token.ident().is_some()
                && next.is_some_and(|t| t.is_punct(',') || t.is_punct(':') || t.is_punct('}')))
                || (token.is_punct('.') && next.is_some_and(|t| t.is_punct('.')))
        };
    }
    fields
}

fn pattern_type_prefixes(tokens: &[Token]) -> Vec<bool> {
    let mut path_starts = Vec::with_capacity(tokens.len());
    let mut prefixes = Vec::with_capacity(tokens.len());
    let mut types = Vec::with_capacity(tokens.len());
    for index in 0..tokens.len() {
        let start = if index >= 3
            && is_path_separator(tokens, index - 2)
            && tokens[index - 3].ident().is_some()
        {
            path_starts[index - 3]
        } else {
            index
        };
        path_starts.push(start);
        let prefix = if index > 0 && is_pattern_type_qualifier(&tokens[index - 1]) {
            prefixes[index - 1]
        } else {
            index
        };
        prefixes.push(prefix);
        let start = if start >= 2 && is_path_separator(tokens, start - 2) {
            start - 2
        } else {
            start
        };
        let start = prefixes[start];
        types.push(start.checked_sub(1).is_some_and(|before| {
            let token = &tokens[before];
            (token.is_punct('>') && before > 0 && tokens[before - 1].is_punct('-'))
                || NON_PATTERN_KEYWORDS
                    .iter()
                    .any(|keyword| token.is_ident(keyword))
        }));
    }
    types
}

fn is_pattern_type_qualifier(token: &Token) -> bool {
    token.is_punct('&')
        || token.is_punct('*')
        || token.is_ident("mut")
        || token.is_ident("const")
        || matches!(token.kind, Tok::Other | Tok::Lifetime)
}

fn repeated_tool_attribute(attribute: &[Token]) -> bool {
    let mut index = 0;
    while index + 1 < attribute.len() {
        if attribute[index].is_punct('$') && attribute[index + 1].is_punct('(') {
            let end = closing(attribute, index + 1) + 1;
            if attribute.get(end).is_some_and(|token| {
                token.is_punct('*') || token.is_punct('+') || token.is_punct('?')
            }) && is_path_separator(attribute, end + 1)
                && attribute
                    .get(end + 3)
                    .is_some_and(|token| DRAWING_LINTS.iter().any(|lint| token.is_ident(lint)))
            {
                return true;
            }
            index = end;
        }
        index += 1;
    }
    false
}

fn is_silencing_attribute(token: &Token) -> bool {
    token
        .ident()
        .is_some_and(|name| SILENCING_ATTRIBUTES.contains(&name))
}

fn silencing_violations(
    path: &Path,
    tokens: &[Token],
    source: usize,
    covered: &BTreeSet<(usize, usize)>,
) -> Vec<Violation> {
    let mut violations = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if !token.is_punct('#') {
            continue;
        }
        let open = if tokens.get(index + 1).is_some_and(|t| t.is_punct('!')) {
            index + 2
        } else {
            index + 1
        };
        if !tokens.get(open).is_some_and(|t| t.is_punct('[')) {
            continue;
        }
        let attribute = &tokens[open..=closing(tokens, open).min(tokens.len() - 1)];
        let silences = attribute.iter().any(is_silencing_attribute)
            && attribute
                .iter()
                .any(|t| DRAWING_LINTS.iter().any(|lint| t.is_ident(lint)));
        let dynamic_tool = attribute.windows(5).any(|part| {
            part[0].is_punct('$')
                && part[1].ident().is_some()
                && part[2].is_punct(':')
                && part[3].is_punct(':')
                && DRAWING_LINTS.iter().any(|lint| part[4].is_ident(lint))
        }) || (covered.contains(&(source, index))
            && repeated_tool_attribute(attribute));
        let literal_tool = attribute.windows(4).any(|part| {
            part[0].is_ident("clippy")
                && part[1].is_punct(':')
                && part[2].is_punct(':')
                && DRAWING_LINTS.iter().any(|lint| part[3].is_ident(lint))
        });
        if silences && (!dynamic_tool || literal_tool || !covered.contains(&(source, index))) {
            violations.push(Violation::at_line(
                CiStep::Screen,
                path,
                token.line,
                "C1: silences clippy::disallowed_methods or clippy::disallowed_fields; the ban on ratatui drawing cannot be allowed or expected in jackin-tui",
            ));
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::Path;

    use super::{Check, CiStep, Repo, SCREEN_LIB, ScreenCheck, Violation};

    #[test]
    fn alias_budget_reports_an_explicit_screen_violation() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let status = jackin_testkit::git_command()
            .args(["init", "-q"])
            .current_dir(root)
            .status()?;
        assert!(status.success(), "git init exited with {status}");
        fs::create_dir_all(root.join("crates/jackin-tui/src"))?;
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/jackin-tui\"]\nresolver = \"3\"\n",
        )?;
        fs::write(
            root.join("crates/jackin-tui/Cargo.toml"),
            "[package]\nname = \"jackin-tui\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )?;
        fs::write(
            root.join(SCREEN_LIB),
            "use ratatui::buffer::Buffer;\n\
             pub type Identity<T> = T;\n\
             mod aliases { pub use super::Identity as Forward; }\n\
             fn view(buf: Buffer, imported: Buffer) {\n\
             \x20   let _: Option<Identity::<Buffer>> = None;\n\
             \x20   let Identity::<Buffer> { content, .. } = buf;\n\
             \x20   let aliases::Forward::<Buffer> { content, .. } = imported;\n\
             }\n",
        )?;
        let repo = Repo::open(root.to_owned())?;
        let normal = ScreenCheck::with_allowed(&[]);
        let import_limited = ScreenCheck {
            alias_work_limit: 48,
            ..normal
        };
        let capacity_limited = ScreenCheck {
            alias_work_limit: 3,
            ..normal
        };
        let path = Path::new(SCREEN_LIB);
        let destructures = |line| {
            Violation::at_line(
                CiStep::Screen,
                path,
                line,
                "C1: destructures a ratatui Buffer; its cells are public fields, and jackin-tui draws nothing",
            )
        };
        let exhausted = |line| {
            Violation::at_line(
                CiStep::Screen,
                path,
                line,
                "C1: Screen alias resolution exceeded its work limit for this pattern",
            )
        };
        assert_eq!(normal.run(&repo), [destructures(6), destructures(7)]);
        assert_eq!(import_limited.run(&repo), [destructures(6), exhausted(7)]);
        assert_eq!(capacity_limited.run(&repo), [exhausted(6), exhausted(7)]);
        Ok(())
    }
}
