//! `cargo ratchet`: counts of patterns the v2.0.0 review flagged, which may
//! only go down.
//!
//! Each count is compared with `xtask/ratchet-baseline.txt`. A count above its
//! baseline fails. A count below it fails too, and asks for the baseline to be
//! lowered with `cargo ratchet --update`, so a win cannot be spent later.
//!
//! The counter parses `crates/fosfora-app/src` with `syn`, starting at
//! `lib.rs` and `main.rs` and following `mod` declarations. It never matches
//! source text, so comments, string literals and doc examples cannot move a
//! count. Code is test code when it sits under `#[cfg(test)]` or `#[test]`, or
//! in a file whose every `mod` declaration does.
//!
//! What is counted, and where:
//!
//! - `insert_temp`, `remove_temp`: method calls of that name, outside tests.
//! - `result_string`: types of the form `Result<_, String>`, outside tests.
//! - `long_functions`: functions and methods whose body has code on more than
//!   100 lines, outside tests. Blank and comment-only lines do not count.
//! - `allow_dead_code`, `allow_too_many_arguments`, `allow_other`: lints named
//!   in `allow` attributes, tests included.
//! - `workspace_lint_allows`: lints set to `allow` in the root `Cargo.toml`.
//!
//! A macro's arguments are parsed as expressions where that works
//! (`format!`, `assert!`, `vec![a, b]`). Where it does not, the method-call
//! counts fall back to the macro's tokens, and a type inside it is not seen.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use proc_macro2::{Span, TokenStream, TokenTree};
use quote::ToTokens;
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Meta, Token};

const SRC: &str = "crates/fosfora-app/src";
const BASELINE: &str = "xtask/ratchet-baseline.txt";
const LONG_FUNCTION_LINES: usize = 100;

/// The ratcheted counts, in the order the baseline file lists them.
const KEYS: [&str; 8] = [
    "insert_temp",
    "remove_temp",
    "result_string",
    "long_functions",
    "allow_dead_code",
    "allow_too_many_arguments",
    "allow_other",
    "workspace_lint_allows",
];

/// Reported, not ratcheted: a clone is often right, so a rising count is not
/// by itself a regression.
const CLONE_CALLS: &str = "clone_calls";

const USAGE: &str = "\
cargo ratchet [--update | --list <count>]

  (no option)      Compare each count with xtask/ratchet-baseline.txt
  --update         Lower the baseline to the current counts (refuses to raise one)
  --list <count>   Print every site of one count as file:line
";

/// One counted occurrence.
struct Site {
    key: &'static str,
    file: PathBuf,
    line: usize,
    note: String,
}

pub fn run(args: &[String]) -> Result<String, String> {
    let root = super::repo_root();
    let sites = count_tree(&root)?;
    let now = totals(&sites);
    match args.first().map(String::as_str) {
        None => check(&root, &now),
        Some("--update") => update(&root, &now),
        Some("--list") => {
            let key = args
                .get(1)
                .ok_or_else(|| format!("`--list` needs a count\n\n{USAGE}"))?;
            if !KEYS.contains(&key.as_str()) && key != CLONE_CALLS {
                return Err(format!(
                    "unknown count `{key}`: one of {}, {CLONE_CALLS}",
                    KEYS.join(", ")
                ));
            }
            let mut out = String::new();
            for s in sites.iter().filter(|s| s.key == key) {
                let _ = writeln!(out, "{}:{} {}", s.file.display(), s.line, s.note);
            }
            Ok(out)
        }
        Some("--help" | "-h") => Ok(USAGE.to_string()),
        Some(other) => Err(format!("unknown option `{other}`\n\n{USAGE}")),
    }
}

fn totals(sites: &[Site]) -> BTreeMap<&'static str, usize> {
    let mut now: BTreeMap<&'static str, usize> = KEYS.iter().map(|k| (*k, 0)).collect();
    now.insert(CLONE_CALLS, 0);
    for s in sites {
        *now.entry(s.key).or_insert(0) += 1;
    }
    now
}

fn check(root: &Path, now: &BTreeMap<&'static str, usize>) -> Result<String, String> {
    let base = read_baseline(root)?;
    let mut out = String::new();
    let mut up = String::new();
    let mut down = false;
    for key in KEYS {
        let n = now[key];
        let b = *base
            .get(key)
            .ok_or_else(|| format!("{BASELINE} has no line for `{key}`"))?;
        let _ = writeln!(out, "{key:<26} {n:>5}  (baseline {b})");
        if n > b {
            let _ = writeln!(
                up,
                "{key} went up: {b} -> {n}. Remove the new one, or see every site with \
                 `cargo ratchet --list {key}`."
            );
        } else if n < b {
            down = true;
            let _ = writeln!(up, "{key} went down: {b} -> {n}.");
        }
    }
    let _ = writeln!(
        out,
        "{CLONE_CALLS:<26} {:>5}  (not ratcheted)",
        now[CLONE_CALLS]
    );
    if up.is_empty() {
        return Ok(out);
    }
    if down {
        let _ = writeln!(
            up,
            "Lower the baseline for the counts that went down: run `cargo ratchet --update` \
             and commit {BASELINE}."
        );
    }
    Err(format!("ratchet failed\n{up}\n{out}"))
}

fn update(root: &Path, now: &BTreeMap<&'static str, usize>) -> Result<String, String> {
    let base = read_baseline(root).unwrap_or_default();
    for key in KEYS {
        if let Some(b) = base.get(key)
            && now[key] > *b
        {
            return Err(format!(
                "{key} went up: {b} -> {}. `--update` only lowers a baseline. To raise one, \
                 edit {BASELINE} by hand and say why in the commit.",
                now[key]
            ));
        }
    }
    let mut text = String::from(
        "# Counts that may only go down. `cargo ratchet` checks them, and\n\
         # `cargo ratchet --update` lowers them. See xtask/src/ratchet.rs for what\n\
         # each one counts.\n",
    );
    for key in KEYS {
        let _ = writeln!(text, "{key} = {}", now[key]);
    }
    let path = root.join(BASELINE);
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("wrote {BASELINE}\n"))
}

fn read_baseline(root: &Path) -> Result<BTreeMap<String, usize>, String> {
    let path = root.join(BASELINE);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut base = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parsed = line
            .split_once('=')
            .and_then(|(k, v)| Some((k.trim().to_string(), v.trim().parse::<usize>().ok()?)));
        let (key, value) = parsed.ok_or_else(|| format!("{BASELINE}: cannot read `{line}`"))?;
        base.insert(key, value);
    }
    Ok(base)
}

/// Count everything under the repository at `root`.
fn count_tree(root: &Path) -> Result<Vec<Site>, String> {
    let src = root.join(SRC);
    let files = module_files(&src)?;
    let mut sites = Vec::new();
    for (path, (ast, test)) in &files {
        let rel = path.strip_prefix(root).unwrap_or(path);
        count_file(ast, rel, *test, &mut sites);
    }
    workspace_lint_allows(root, &mut sites)?;
    Ok(sites)
}

/// Every source file of the crate, parsed, with whether it is test-only.
///
/// Walks `mod` declarations from the crate roots the way the compiler does. A
/// file is test-only when every declaration that reaches it is under
/// `#[cfg(test)]`. A `.rs` file no declaration reaches is an error, so nothing
/// can sit outside the count.
fn module_files(src: &Path) -> Result<BTreeMap<PathBuf, (syn::File, bool)>, String> {
    let mut files: BTreeMap<PathBuf, (syn::File, bool)> = BTreeMap::new();
    let mut queue: VecDeque<(PathBuf, bool)> = VecDeque::new();
    for name in ["lib.rs", "main.rs"] {
        let path = src.join(name);
        if path.is_file() {
            queue.push_back((path, false));
        }
    }
    if queue.is_empty() {
        return Err(format!("no lib.rs or main.rs in {}", src.display()));
    }
    while let Some((path, test)) = queue.pop_front() {
        if let Some(entry) = files.get_mut(&path) {
            if !entry.1 || test {
                continue;
            }
            // Reached before as test-only, and now from ordinary code.
            entry.1 = false;
        } else {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let ast = syn::parse_file(&text)
                .map_err(|e| format!("{}:{}: {e}", path.display(), e.span().start().line))?;
            files.insert(path.clone(), (ast, test));
        }
        let mut found = Vec::new();
        child_modules(
            &files[&path].0.items,
            &path,
            &mut Vec::new(),
            test,
            &mut found,
        )?;
        queue.extend(found);
    }

    let mut on_disk = Vec::new();
    rust_files(src, &mut on_disk)?;
    let orphans: Vec<String> = on_disk
        .iter()
        .filter(|p| !files.contains_key(*p))
        .map(|p| p.display().to_string())
        .collect();
    if !orphans.is_empty() {
        return Err(format!(
            "no `mod` declaration reaches these files, so they cannot be counted:\n  {}",
            orphans.join("\n  ")
        ));
    }
    Ok(files)
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            rust_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// The files `items` declares with `mod name;`, including ones declared inside
/// inline `mod name { .. }` blocks.
fn child_modules(
    items: &[syn::Item],
    file: &Path,
    inline: &mut Vec<String>,
    test: bool,
    out: &mut Vec<(PathBuf, bool)>,
) -> Result<(), String> {
    for item in items {
        let syn::Item::Mod(m) = item else { continue };
        let test = test || is_test(&m.attrs);
        let name = m.ident.unraw().to_string();
        if let Some((_, items)) = &m.content {
            inline.push(name);
            child_modules(items, file, inline, test, out)?;
            inline.pop();
            continue;
        }
        let parent = file.parent().unwrap_or_else(|| Path::new("."));
        if let Some(explicit) = path_attribute(&m.attrs) {
            if !inline.is_empty() {
                return Err(format!(
                    "{}: `#[path]` on `mod {name}` inside an inline module is not handled",
                    file.display()
                ));
            }
            out.push((parent.join(explicit), test));
            continue;
        }
        let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let mut dir = if matches!(stem, "mod" | "lib" | "main") {
            parent.to_path_buf()
        } else {
            parent.join(stem)
        };
        dir.extend(inline.iter());
        let flat = dir.join(format!("{name}.rs"));
        let nested = dir.join(&name).join("mod.rs");
        match (flat.is_file(), nested.is_file()) {
            (true, false) => out.push((flat, test)),
            (false, true) => out.push((nested, test)),
            _ => {
                return Err(format!(
                    "{}: cannot find the file for `mod {name}`",
                    file.display()
                ));
            }
        }
    }
    Ok(())
}

fn path_attribute(attrs: &[Attribute]) -> Option<String> {
    attrs.iter().find_map(|a| {
        let Meta::NameValue(nv) = &a.meta else {
            return None;
        };
        if !nv.path.is_ident("path") {
            return None;
        }
        match &nv.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => Some(s.value()),
            _ => None,
        }
    })
}

/// Whether these attributes make their item test-only: `#[test]`, or a
/// `#[cfg(..)]` that cannot hold without `test`.
fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        if a.path().is_ident("test") {
            return true;
        }
        a.path().is_ident("cfg") && a.parse_args::<Meta>().is_ok_and(|m| requires_test(&m))
    })
}

fn requires_test(meta: &Meta) -> bool {
    match meta {
        Meta::Path(p) => p.is_ident("test"),
        Meta::List(list) => {
            let Ok(inner) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            else {
                return false;
            };
            if list.path.is_ident("all") {
                inner.iter().any(requires_test)
            } else if list.path.is_ident("any") {
                !inner.is_empty() && inner.iter().all(requires_test)
            } else {
                false
            }
        }
        Meta::NameValue(_) => false,
    }
}

fn count_file(ast: &syn::File, file: &Path, test: bool, sites: &mut Vec<Site>) {
    let mut counter = Counter { file, test, sites };
    counter.visit_file(ast);
}

struct Counter<'a> {
    file: &'a Path,
    test: bool,
    sites: &'a mut Vec<Site>,
}

impl Counter<'_> {
    fn site(&mut self, key: &'static str, span: Span, note: String) {
        self.sites.push(Site {
            key,
            file: self.file.to_path_buf(),
            line: span.start().line,
            note,
        });
    }

    /// Run `f` with the test flag raised if `attrs` make the node test-only.
    fn scoped(&mut self, attrs: &[Attribute], f: impl FnOnce(&mut Self)) {
        let was = self.test;
        self.test = was || is_test(attrs);
        f(self);
        self.test = was;
    }

    fn method(&mut self, name: &proc_macro2::Ident, no_args: bool) {
        if self.test {
            return;
        }
        if name == "insert_temp" {
            self.site("insert_temp", name.span(), String::new());
        } else if name == "remove_temp" {
            self.site("remove_temp", name.span(), String::new());
        } else if name == "clone" && no_args {
            self.site(CLONE_CALLS, name.span(), String::new());
        }
    }

    fn function(&mut self, sig: &syn::Signature, block: &syn::Block) {
        if self.test {
            return;
        }
        let lines = code_lines(block);
        if lines > LONG_FUNCTION_LINES {
            let note = format!("{} ({lines} lines)", sig.ident);
            self.site("long_functions", sig.ident.span(), note);
        }
    }

    fn allows(&mut self, lints: &Punctuated<Meta, Token![,]>) {
        for lint in lints {
            // `reason = ".."` is a name-value, not a lint.
            let Meta::Path(path) = lint else { continue };
            let name = path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            let key = match name.as_str() {
                "dead_code" => "allow_dead_code",
                "clippy::too_many_arguments" => "allow_too_many_arguments",
                _ => "allow_other",
            };
            self.site(key, path.span(), name);
        }
    }

    /// Method calls in a macro body that did not parse as expressions.
    fn scan_tokens(&mut self, tokens: TokenStream) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        for (i, tree) in trees.iter().enumerate() {
            match tree {
                TokenTree::Group(g) => self.scan_tokens(g.stream()),
                TokenTree::Ident(name) => {
                    let after_dot =
                        i > 0 && matches!(&trees[i - 1], TokenTree::Punct(p) if p.as_char() == '.');
                    let args = match trees.get(i + 1) {
                        Some(TokenTree::Group(g))
                            if g.delimiter() == proc_macro2::Delimiter::Parenthesis =>
                        {
                            Some(g.stream().is_empty())
                        }
                        _ => None,
                    };
                    if let (true, Some(no_args)) = (after_dot, args) {
                        self.method(name, no_args);
                    }
                }
                _ => {}
            }
        }
    }
}

/// The number of lines inside `block`'s braces that carry at least one token.
/// Comments and blank lines carry none. A multi-line literal counts every line
/// it spans.
fn code_lines(block: &syn::Block) -> usize {
    fn mark(tokens: TokenStream, lines: &mut BTreeSet<usize>) {
        for tree in tokens {
            if let TokenTree::Group(g) = tree {
                lines.insert(g.span_open().start().line);
                lines.insert(g.span_close().start().line);
                mark(g.stream(), lines);
            } else {
                let span = tree.span();
                lines.extend(span.start().line..=span.end().line);
            }
        }
    }
    let mut lines = BTreeSet::new();
    for stmt in &block.stmts {
        mark(stmt.to_token_stream(), &mut lines);
    }
    // Keep only lines inside the braces: a token without a source position
    // reports line 0.
    let open = block.brace_token.span.open().start().line;
    let close = block.brace_token.span.close().start().line;
    lines.retain(|l| (open..=close).contains(l));
    lines.len()
}

/// Visit overrides that only carry the test flag down through `attrs`.
macro_rules! test_scoped {
    ($($method:ident: $ty:ident),* $(,)?) => {
        $(
            fn $method(&mut self, node: &'ast syn::$ty) {
                self.scoped(&node.attrs, |s| visit::$method(s, node));
            }
        )*
    };
}

impl<'ast> Visit<'ast> for Counter<'_> {
    test_scoped! {
        visit_item_mod: ItemMod,
        visit_item_impl: ItemImpl,
        visit_item_trait: ItemTrait,
        visit_item_struct: ItemStruct,
        visit_item_enum: ItemEnum,
        visit_item_union: ItemUnion,
        visit_item_const: ItemConst,
        visit_item_static: ItemStatic,
        visit_item_type: ItemType,
        visit_item_use: ItemUse,
        visit_item_macro: ItemMacro,
        visit_impl_item_const: ImplItemConst,
        visit_impl_item_type: ImplItemType,
        visit_trait_item_const: TraitItemConst,
        visit_trait_item_type: TraitItemType,
        visit_field: Field,
        visit_variant: Variant,
        visit_local: Local,
        visit_arm: Arm,
        visit_expr_block: ExprBlock,
        visit_expr_if: ExprIf,
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.scoped(&node.attrs, |s| {
            s.function(&node.sig, &node.block);
            visit::visit_item_fn(s, node);
        });
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.scoped(&node.attrs, |s| {
            s.function(&node.sig, &node.block);
            visit::visit_impl_item_fn(s, node);
        });
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        self.scoped(&node.attrs, |s| {
            if let Some(block) = &node.default {
                s.function(&node.sig, block);
            }
            visit::visit_trait_item_fn(s, node);
        });
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        self.method(&node.method, node.args.is_empty());
        visit::visit_expr_method_call(self, node);
    }

    fn visit_type_path(&mut self, node: &'ast syn::TypePath) {
        if !self.test
            && let Some(last) = node.path.segments.last()
            && last.ident == "Result"
            && let syn::PathArguments::AngleBracketed(args) = &last.arguments
            && args.args.len() == 2
            && let Some(syn::GenericArgument::Type(syn::Type::Path(err))) = args.args.last()
            && err.qself.is_none()
            && err
                .path
                .segments
                .last()
                .is_some_and(|s| s.ident == "String" && s.arguments.is_none())
        {
            self.site("result_string", last.ident.span(), String::new());
        }
        visit::visit_type_path(self, node);
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        let list = Punctuated::<Meta, Token![,]>::parse_terminated;
        if attr.path().is_ident("allow") {
            if let Ok(lints) = attr.parse_args_with(list) {
                self.allows(&lints);
            }
        } else if attr.path().is_ident("cfg_attr")
            && let Ok(parts) = attr.parse_args_with(list)
        {
            // `cfg_attr(predicate, allow(..), ..)`: the predicate is first.
            for part in parts.iter().skip(1) {
                if let Meta::List(inner) = part
                    && inner.path.is_ident("allow")
                    && let Ok(lints) = inner.parse_args_with(list)
                {
                    self.allows(&lints);
                }
            }
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let args = Punctuated::<syn::Expr, Token![,]>::parse_terminated;
        if let Ok(exprs) = mac.parse_body_with(args) {
            // The parsed arguments do not live as long as the file, so they
            // get a visitor of their own over the same site list.
            let mut inner = Counter {
                file: self.file,
                test: self.test,
                sites: self.sites,
            };
            for expr in &exprs {
                inner.visit_expr(expr);
            }
        } else {
            self.scan_tokens(mac.tokens.clone());
        }
    }
}

/// Lints the root `Cargo.toml` sets to `allow` under `[workspace.lints.*]`.
///
/// Read line by line. That is exact for this table as long as it stays one
/// lint per line, which is how it is written. A `#` starts a comment in TOML,
/// so a commented-out entry does not start with a lint name and is skipped.
fn workspace_lint_allows(root: &Path, sites: &mut Vec<Site>) -> Result<(), String> {
    let path = root.join("Cargo.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut in_lints = false;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') {
            in_lints = line.starts_with("[workspace.lints");
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let is_name = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        let value = value.split('#').next().unwrap_or("").trim();
        let allows = value == "\"allow\""
            || (value.starts_with('{')
                && value
                    .split_once("level")
                    .and_then(|(_, rest)| rest.trim_start().strip_prefix('='))
                    .is_some_and(|rest| rest.trim_start().starts_with("\"allow\"")));
        if in_lints && is_name && allows {
            sites.push(Site {
                key: "workspace_lint_allows",
                file: PathBuf::from("Cargo.toml"),
                line: i + 1,
                note: name.to_string(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(source: &str) -> BTreeMap<&'static str, usize> {
        let ast = syn::parse_file(source).expect("fixture parses");
        let mut sites = Vec::new();
        count_file(&ast, Path::new("fixture.rs"), false, &mut sites);
        totals(&sites)
    }

    // The failure this tool exists to avoid: a text match counting what is
    // written in a comment, a string or a doc example.
    #[test]
    fn comments_and_strings_do_not_count() {
        let n = count(
            r##"
            //! ctx.data_mut(|d| d.insert_temp(id, 1));
            /// fn f() -> Result<(), String>
            // #[allow(dead_code)]
            fn f() {
                let _ = "d.insert_temp(id, 1) Result<(), String> #[allow(dead_code)]";
                let _ = r#"d.remove_temp::<u8>(id)"#;
                /* x.clone() */
            }
            "##,
        );
        assert!(n.values().all(|v| *v == 0), "{n:?}");
    }

    #[test]
    fn real_sites_count_once_each() {
        let n = count(
            r#"
            #[allow(dead_code, clippy::too_many_arguments, unused)]
            fn f(d: &mut D) -> Result<(), String> {
                d.insert_temp(id, 1);
                let _: Option<u8> = d.remove_temp(id);
                let _ = d.name.clone();
                Ok(())
            }
            #[cfg_attr(feature = "x", allow(dead_code))]
            type R<T> = std::result::Result<T, String>;
            fn g() -> Result<(), std::io::Error> { Ok(()) }
            fn h() -> std::io::Result<String> { todo!() }
            "#,
        );
        assert_eq!(n["insert_temp"], 1);
        assert_eq!(n["remove_temp"], 1);
        assert_eq!(n["result_string"], 2);
        assert_eq!(n["allow_dead_code"], 2);
        assert_eq!(n["allow_too_many_arguments"], 1);
        assert_eq!(n["allow_other"], 1);
        assert_eq!(n[CLONE_CALLS], 1);
    }

    #[test]
    fn test_code_is_left_out_except_for_allows() {
        let n = count(
            r#"
            #[cfg(test)]
            mod tests {
                #[allow(dead_code)]
                fn helper(d: &mut D) -> Result<(), String> { d.insert_temp(id, 1); Ok(()) }
            }
            #[test]
            fn t(d: &mut D) { d.insert_temp(id, 1); }
            #[cfg(all(test, feature = "x"))]
            fn u(d: &mut D) { d.insert_temp(id, 1); }
            #[cfg(any(test, feature = "x"))]
            fn shipped(d: &mut D) { d.insert_temp(id, 1); }
            #[cfg(not(test))]
            fn also_shipped(d: &mut D) { d.insert_temp(id, 1); }
            "#,
        );
        assert_eq!(n["insert_temp"], 2);
        assert_eq!(n["result_string"], 0);
        assert_eq!(n["allow_dead_code"], 1);
    }

    #[test]
    fn calls_inside_macros_count() {
        let n = count(
            r#"
            fn f(d: &mut D) {
                // Parses as expressions.
                log::info!("{}", d.insert_temp(id, 1));
                // Does not (`;` in the body), so the tokens are scanned.
                let _ = vec![d.insert_temp(id, 1); 3];
                // A string inside a macro is still a string.
                println!("d.insert_temp(id, 1)");
            }
            "#,
        );
        assert_eq!(n["insert_temp"], 2);
    }

    #[test]
    fn a_long_function_is_counted_by_code_lines() {
        let body = |code: usize, filler: usize| {
            let mut s = String::from("fn f() {\n");
            for i in 0..code {
                let _ = writeln!(s, "    let _a{i} = {i};");
            }
            for _ in 0..filler {
                s.push_str("    // a comment\n\n");
            }
            s.push_str("}\n");
            s
        };
        assert_eq!(count(&body(100, 0))["long_functions"], 0);
        assert_eq!(count(&body(101, 0))["long_functions"], 1);
        // Comments and blank lines do not make a function long.
        assert_eq!(count(&body(100, 500))["long_functions"], 0);
        // A test function is not counted.
        let test = format!("#[test]\n{}", body(101, 0));
        assert_eq!(count(&test)["long_functions"], 0);
    }

    #[test]
    fn workspace_allows_skip_comments_and_other_levels() {
        let dir = std::env::temp_dir().join(format!("ratchet-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace.lints.clippy]\n\
             pedantic = { level = \"warn\", priority = -1 }\n\
             a = \"allow\"\n\
             # b = \"allow\"\n\
             c = { level = \"allow\", priority = 1 } # why\n\
             d = \"warn\"\n\
             [profile.dev]\n\
             e = \"allow\"\n",
        )
        .unwrap();
        let mut sites = Vec::new();
        workspace_lint_allows(&dir, &mut sites).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let names: Vec<&str> = sites.iter().map(|s| s.note.as_str()).collect();
        assert_eq!(names, ["a", "c"]);
    }
}
