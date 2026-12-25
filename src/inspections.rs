//! What is worth changing in C# that the compiler and Roslyn's own analyzers
//! say nothing about. Works on the syntax alone, and goes by the ids that
//! ReSharper has for the same things, so that its comments count here too.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
};

use gpui_kit::component::RopeExt as _;
use lsp_types::{Diagnostic, DiagnosticSeverity, NumberOrString};
use ropey::Rope;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tree_sitter::{Node, Parser};

use crate::csharp;

/// How much something found matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    Off,
    /// Only in the editor.
    Hint,
    Suggestion,
    Warning,
    Error,
}

impl Strength {
    fn severity(self) -> Option<DiagnosticSeverity> {
        Some(match self {
            Self::Off => return None,
            Self::Hint => DiagnosticSeverity::HINT,
            Self::Suggestion => DiagnosticSeverity::INFORMATION,
            Self::Warning => DiagnosticSeverity::WARNING,
            Self::Error => DiagnosticSeverity::ERROR,
        })
    }
}

pub struct Rule {
    pub id: &'static str,
    pub name: &'static str,
    pub usual: Strength,
}

const fn rule(id: &'static str, name: &'static str, usual: Strength) -> Rule {
    Rule { id, name, usual }
}

use Strength::{Hint, Suggestion, Warning};

pub const RULES: &[Rule] = &[
    rule("AsyncVoidMethod", "Async method returns nothing to wait for", Suggestion),
    rule("CompareOfFloatsByEqualityOperator", "Comparison with a fraction by == or !=", Warning),
    rule("ConditionalTernaryEqualBranch", "Both branches of ?: are the same", Warning),
    rule("DoubleNegationOperator", "Double negation", Warning),
    rule("EmptyConstructor", "Empty constructor", Warning),
    rule("EmptyDestructor", "Empty finalizer", Warning),
    rule("EmptyGeneralCatchClause", "Empty general catch clause", Warning),
    rule("EmptyNamespace", "Empty namespace", Warning),
    rule("EmptyRegion", "Empty region", Warning),
    rule("EmptyStatement", "Empty statement", Warning),
    rule("EqualExpressionComparison", "Something compared with itself", Warning),
    rule("InconsistentNaming", "Name that does not follow the usual style", Warning),
    rule("InvertIf", "'if' that can be inverted to reduce nesting", Hint),
    rule("LocalVariableHidesMember", "Local variable hides a member", Warning),
    rule("LockOnThis", "Lock on something others can lock on too", Warning),
    rule("NegativeEqualityExpression", "Negated equality", Suggestion),
    rule("ParameterHidesMember", "Parameter hides a member", Warning),
    rule("RedundantAttributeParentheses", "Redundant parentheses of an attribute", Hint),
    rule("RedundantBaseConstructorCall", "Redundant call of the base constructor", Warning),
    rule("RedundantCatchClause", "Catch clause that only throws again", Warning),
    rule("RedundantEmptyFinallyBlock", "Empty finally block", Warning),
    rule("RedundantIfElseBlock", "Redundant 'else'", Hint),
    rule("RedundantJumpStatement", "Redundant jump", Warning),
    rule("RedundantStringInterpolation", "Interpolation of nothing", Warning),
    rule("StaticMemberInGenericType", "Static field of a generic type", Warning),
    rule("UnusedMember.Global", "Member that is used nowhere in the solution", Suggestion),
    rule("UnusedType.Global", "Type that is used nowhere in the solution", Suggestion),
    rule("VirtualMemberCallInConstructor", "Virtual member called in a constructor", Warning),
];

/// Those that do not matter as much as they usually do.
pub type Strengths = BTreeMap<String, Strength>;

/// The strengths for one file: names are left to Roslyn where an
/// `.editorconfig` has rules for them.
pub fn for_file(path: &Path, own: &Strengths) -> Strengths {
    let mut own = own.clone();
    for folder in path.ancestors().skip(1) {
        let Ok(text) = std::fs::read_to_string(folder.join(".editorconfig")) else { continue };
        if text.contains("dotnet_naming_rule") {
            own.insert("InconsistentNaming".into(), Strength::Off);
            break;
        }
        let plain = text.to_lowercase().replace(' ', "");
        if plain.lines().any(|line| line.trim() == "root=true") {
            break;
        }
    }
    own
}

fn strength(id: &str, own: &Strengths) -> Strength {
    let usual = RULES.iter().find(|rule| rule.id == id).map_or(Strength::Off, |rule| rule.usual);
    own.get(id).copied().unwrap_or(usual)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Remedy {
    Edit(String, Vec<csharp::Change>),
    /// To this name, everywhere.
    Rename(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub id: &'static str,
    pub at: Range<usize>,
    pub message: String,
    pub strength: Strength,
    pub remedy: Option<Remedy>,
}

impl Finding {
    /// As the server would say it, in the editor's columns.
    pub fn diagnostic(&self, text: &Rope) -> Diagnostic {
        Diagnostic {
            severity: self.strength.severity(),
            code: Some(NumberOrString::String(self.id.into())),
            source: Some("RiderCraft".into()),
            ..Diagnostic::new_simple(
                lsp_types::Range::new(text.offset_to_position(self.at.start), text.offset_to_position(self.at.end)),
                self.message.clone(),
            )
        }
    }
}

pub fn parse(text: &str) -> Option<tree_sitter::Tree> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).ok()?;
    parser.parse(text, None)
}

/// Shows every node, in the order of the text.
pub fn walk(text: &str, mut each: impl FnMut(Node)) {
    let Some(tree) = parse(text) else { return };
    let mut waiting = vec![tree.root_node()];
    while let Some(node) = waiting.pop() {
        each(node);
        let children: Vec<_> = node.children(&mut node.walk()).collect();
        waiting.extend(children.into_iter().rev());
    }
}

/// Whether nobody writes this file by hand.
pub fn generated(text: &str) -> bool {
    text.lines().take_while(|line| line.starts_with("//") || line.trim().is_empty()).any(|l| l.contains("<auto-generated"))
}

/// Everything found in one file.
pub fn inspect(text: &str, own: &Strengths) -> Vec<Finding> {
    if generated(text) {
        return Vec::new();
    }
    let Some(tree) = parse(text) else { return Vec::new() };
    let mut look = Look { text, own, found: Vec::new() };
    let mut waiting = vec![tree.root_node()];
    while let Some(node) = waiting.pop() {
        look.at(node);
        waiting.extend(node.children(&mut node.walk()));
    }
    let mut found = look.found;
    let quiet = Quiet::read(text);
    found.retain(|one| !quiet.covers(one.id, line(text, one.at.start)));
    found.sort_by_key(|one| (one.at.start, one.id));
    found
}

fn line(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count()
}

/// The comments that turn inspections off: `// ReSharper disable once EmptyConstructor`.
struct Quiet {
    /// From a line up to another, and which.
    parts: Vec<(Range<usize>, String)>,
}

impl Quiet {
    fn read(text: &str) -> Self {
        let mut parts = Vec::<(Range<usize>, String)>::new();
        for (at, line) in text.lines().enumerate() {
            let Some((_, order)) = line.split_once("// ReSharper ") else { continue };
            let mut words = order.split([' ', ',']).map(str::trim).filter(|word| !word.is_empty());
            let what = words.next();
            let ids: Vec<&str> = words.collect();
            match (what, ids.as_slice()) {
                (Some("disable"), ["once", ids @ ..]) => {
                    // Beside the code, or on a line of its own above it.
                    let alone = line.trim_start().starts_with("//");
                    let on = if alone {
                        let next = text.lines().skip(at + 1).position(|line| !line.trim_start().starts_with("//"));
                        at + 1 + next.unwrap_or(0)
                    } else {
                        at
                    };
                    parts.extend(ids.iter().map(|id| (on..on + 1, id.to_string())));
                }
                (Some("disable"), ids) => parts.extend(ids.iter().map(|id| (at..usize::MAX, id.to_string()))),
                (Some("restore"), ids) => {
                    for (range, id) in &mut parts {
                        if range.end == usize::MAX && (ids.contains(&id.as_str()) || ids.contains(&"All")) {
                            range.end = at;
                        }
                    }
                }
                _ => {}
            }
        }
        Self { parts }
    }

    fn covers(&self, id: &str, line: usize) -> bool {
        self.parts.iter().any(|(range, which)| range.contains(&line) && (which == id || which == "All"))
    }
}

struct Look<'a> {
    text: &'a str,
    own: &'a Strengths,
    found: Vec<Finding>,
}

fn kids<'a>(node: Node<'a>) -> Vec<Node<'a>> {
    node.named_children(&mut node.walk()).collect()
}

fn child<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    node.children(&mut node.walk()).find(|child| child.kind() == kind)
}

fn is_type(node: Node) -> bool {
    matches!(
        node.kind(),
        "class_declaration" | "struct_declaration" | "record_declaration" | "interface_declaration" | "enum_declaration"
    )
}

fn around<'a>(node: Node<'a>, fits: impl Fn(Node) -> bool) -> Option<Node<'a>> {
    std::iter::successors(node.parent(), Node::parent).find(|node| fits(*node))
}

/// Whether nothing after it in its block is reached.
fn leaves(node: Node) -> bool {
    match node.kind() {
        "return_statement" | "throw_statement" | "break_statement" | "continue_statement" => true,
        "block" => kids(node).into_iter().rfind(|child| child.kind() != "comment").is_some_and(leaves),
        _ => false,
    }
}

impl<'a> Look<'a> {
    fn say(&self, node: Node) -> &'a str {
        &self.text[node.byte_range()]
    }

    fn has(&self, node: Node, modifier: &str) -> bool {
        node.children(&mut node.walk()).any(|child| child.kind() == "modifier" && self.say(child) == modifier)
    }

    fn add(&mut self, id: &'static str, at: Range<usize>, message: impl Into<String>, remedy: Option<Remedy>) {
        let strength = strength(id, self.own);
        if strength != Strength::Off {
            self.found.push(Finding { id, at, message: message.into(), strength, remedy });
        }
    }

    /// Takes something away, with its lines if nothing else is on them.
    fn without(&self, title: &str, range: Range<usize>) -> Option<Remedy> {
        let start = self.text[..range.start].rfind('\n').map_or(0, |at| at + 1);
        let end = self.text[range.end..].find('\n').map_or(self.text.len(), |at| range.end + at + 1);
        let alone = self.text[start..range.start].trim().is_empty() && self.text[range.end..end].trim().is_empty();
        let range = if alone { start..end } else { range };
        Some(Remedy::Edit(title.into(), vec![(range, String::new())]))
    }

    fn at(&mut self, node: Node<'a>) {
        if node.is_error() || node.is_missing() {
            return;
        }
        // What does not parse is being typed.
        let whole = !node.has_error();
        match node.kind() {
            "catch_clause" if whole => self.catch(node),
            "finally_clause" if whole => {
                if child(node, "block").is_some_and(|block| block.named_child_count() == 0)
                    && node.parent().and_then(|parent| child(parent, "catch_clause")).is_some()
                {
                    let remedy = self.without("Remove the empty finally block", node.byte_range());
                    self.add("RedundantEmptyFinallyBlock", node.byte_range(), "Empty finally block is redundant", remedy);
                }
            }
            "constructor_declaration" if whole => self.constructor(node),
            "destructor_declaration" if whole => {
                if child(node, "block").is_some_and(|block| block.named_child_count() == 0) {
                    let remedy = self.without("Remove the empty finalizer", node.byte_range());
                    self.add("EmptyDestructor", node.byte_range(), "Empty finalizer is redundant and costs time", remedy);
                }
            }
            "empty_statement" if node.parent().is_some_and(|parent| parent.kind() == "block") => {
                let remedy = self.without("Remove the empty statement", node.byte_range());
                self.add("EmptyStatement", node.byte_range(), "Empty statement is redundant", remedy);
            }
            "namespace_declaration" if whole => {
                if child(node, "declaration_list").is_some_and(|list| list.named_child_count() == 0) {
                    let remedy = self.without("Remove the empty namespace", node.byte_range());
                    self.add("EmptyNamespace", node.byte_range(), "Namespace is empty", remedy);
                }
            }
            "preproc_region" => {
                if let Some(end) = node.next_sibling().filter(|next| next.kind() == "preproc_endregion") {
                    let range = node.start_byte()..end.start_byte() + self.say(end).trim_end().len();
                    let remedy = self.without("Remove the empty region", range.clone());
                    self.add("EmptyRegion", range.start..range.start + self.say(node).trim_end().len(), "Region is empty", remedy);
                }
            }
            "if_statement" if whole => self.condition(node),
            "return_statement" | "continue_statement" if whole => self.jump(node),
            "interpolated_string_expression" if whole => self.interpolation(node),
            "binary_expression" if whole => self.comparison(node),
            "prefix_unary_expression" if whole => self.negation(node),
            "conditional_expression" if whole => {
                let part = |name| node.child_by_field_name(name).map(|node| self.say(node));
                if let (Some(yes), Some(no)) = (part("consequence"), part("alternative"))
                    && yes == no
                {
                    self.add("ConditionalTernaryEqualBranch", node.byte_range(), "Both branches of '?:' are the same", None);
                }
            }
            "lock_statement" if whole => {
                let on = node.children(&mut node.walk()).find(|on| self.say(*on) == "this" || on.kind() == "typeof_expression");
                if let Some(on) = on {
                    self.add("LockOnThis", on.byte_range(), format!("'{}' can be locked by others too", self.say(on)), None);
                }
            }
            "attribute" if whole => {
                if let Some(list) = child(node, "attribute_argument_list").filter(|list| list.named_child_count() == 0) {
                    let remedy = Remedy::Edit("Remove the parentheses".into(), vec![(list.byte_range(), String::new())]);
                    self.add("RedundantAttributeParentheses", list.byte_range(), "Parentheses are redundant", Some(remedy));
                }
            }
            "invocation_expression" if whole => self.call(node),
            "method_declaration" if whole => {
                let parameters = node.child_by_field_name("parameters").map_or("", |node| self.say(node));
                let nothing = node.child_by_field_name("returns").is_some_and(|node| self.say(node) == "void");
                // Handlers of events cannot be otherwise.
                if nothing && self.has(node, "async") && !parameters.contains("EventArgs") && !self.has(node, "override")
                    && let Some(name) = node.child_by_field_name("name")
                {
                    let message = "Nothing can wait for an 'async void' method, and what it throws ends the program";
                    self.add("AsyncVoidMethod", name.byte_range(), message, None);
                }
            }
            "field_declaration" if whole && self.has(node, "static") => {
                let of = around(node, is_type);
                let shared = node.children(&mut node.walk()).any(|child| child.kind() == "attribute_list");
                if of.is_some_and(|of| child(of, "type_parameter_list").is_some()) && !shared {
                    for name in declared(node) {
                        self.add(
                            "StaticMemberInGenericType",
                            name.byte_range(),
                            "Each type made from this generic one has its own value of the static field",
                            None,
                        );
                    }
                }
            }
            _ => {}
        }
        if node.kind() == "identifier" {
            self.name(node);
        }
    }

    fn catch(&mut self, node: Node<'a>) {
        let Some(body) = node.child_by_field_name("body").or_else(|| child(node, "block")) else { return };
        let kind = child(node, "catch_declaration").and_then(|of| of.child_by_field_name("type")).map(|of| self.say(of));
        let general = matches!(kind, None | Some("Exception" | "System.Exception")) && child(node, "catch_filter_clause").is_none();
        let word = node.start_byte()..node.start_byte() + "catch".len();
        if general && body.named_child_count() == 0 {
            self.add("EmptyGeneralCatchClause", word, "Empty general catch clause hides every error", None);
            return;
        }
        let only = kids(body);
        let again = only.len() == 1 && only[0].kind() == "throw_statement" && only[0].named_child_count() == 0;
        let last = node.next_named_sibling().is_none_or(|next| next.kind() != "catch_clause");
        if again && last && child(node, "catch_filter_clause").is_none() {
            // Without any other, `try` cannot do without it.
            let siblings = node.parent().map_or(0, |parent| {
                kids(parent).iter().filter(|kid| matches!(kid.kind(), "catch_clause" | "finally_clause")).count()
            });
            let remedy = (siblings > 1).then(|| self.without("Remove the catch clause", node.byte_range())).flatten();
            self.add("RedundantCatchClause", word, "Catch clause only throws again", remedy);
        }
    }

    fn constructor(&mut self, node: Node<'a>) {
        let call = child(node, "constructor_initializer");
        let empty = |list: Option<Node>| list.is_some_and(|list| list.named_child_count() == 0);
        let to_base = call.filter(|call| {
            self.say(*call).trim_start_matches(':').trim_start().starts_with("base") && empty(child(*call, "argument_list"))
        });
        if let Some(call) = to_base {
            let start = self.text[..call.start_byte()].trim_end().len();
            let remedy = Remedy::Edit("Remove the call".into(), vec![(start..call.end_byte(), String::new())]);
            self.add("RedundantBaseConstructorCall", call.byte_range(), "Call of the base constructor is redundant", Some(remedy));
        }
        let Some(of) = around(node, is_type).filter(|of| of.kind() == "class_declaration") else { return };
        let others = child(of, "declaration_list").map_or(0, |list| {
            kids(list).iter().filter(|kid| kid.kind() == "constructor_declaration" && !self.has(**kid, "static")).count()
        });
        let public = self.has(node, "public") && !self.has(of, "abstract") || self.has(node, "static");
        // Another part of the type may have more constructors.
        let alone = others == 1 && !self.has(of, "partial") && child(of, "parameter_list").is_none();
        if empty(child(node, "block"))
            && empty(node.child_by_field_name("parameters"))
            && public
            && (alone || self.has(node, "static"))
            && (call.is_none() || to_base.is_some())
            && child(node, "attribute_list").is_none()
            // Without a static constructor, fields may get their values earlier.
            && !self.has(node, "static")
            && let Some(name) = node.child_by_field_name("name")
        {
            let remedy = self.without("Remove the empty constructor", node.byte_range());
            self.add("EmptyConstructor", name.byte_range(), "Empty constructor is redundant", remedy);
        }
    }

    fn condition(&mut self, node: Node<'a>) {
        let word = node.start_byte()..node.start_byte() + 2;
        let Some(yes) = node.child_by_field_name("consequence") else { return };
        if let Some(no) = node.child_by_field_name("alternative") {
            let Some(other) = node.children(&mut node.walk()).find(|child| child.kind() == "else") else { return };
            if !leaves(yes) || node.parent().is_none_or(|parent| parent.kind() != "block") {
                return;
            }
            let own = |node: &Node| matches!(node.kind(), "local_declaration_statement" | "local_function_statement");
            let remedy = match no.kind() {
                "if_statement" => Some(vec![(other.start_byte()..no.start_byte(), self.line_start(node))]),
                "block" if !kids(no).iter().any(own) => Some(self.unwrap(node, other, no)),
                _ => None,
            };
            let remedy = remedy.map(|edits| Remedy::Edit("Remove redundant 'else'".into(), edits));
            self.add("RedundantIfElseBlock", other.byte_range(), "'else' is redundant, as what is before it never gets here", remedy);
            return;
        }
        // The last thing that a method or loop does, and quite a lot of it.
        let Some(block) = node.parent().filter(|parent| parent.kind() == "block") else { return };
        let last = kids(block).into_iter().rfind(|kid| kid.kind() != "comment") == Some(node);
        let ends = block.parent().is_some_and(|of| match of.kind() {
            "method_declaration" => of.child_by_field_name("returns").is_some_and(|kind| self.say(kind) == "void"),
            "constructor_declaration" | "foreach_statement" | "for_statement" | "while_statement" => true,
            _ => false,
        });
        if last && ends && yes.kind() == "block" && kids(yes).len() > 2 {
            self.add("InvertIf", word, "Invert 'if' to reduce nesting", None);
        }
    }

    /// A line break and what the line of a node starts with.
    fn line_start(&self, node: Node) -> String {
        let start = self.text[..node.start_byte()].rfind('\n').map_or(0, |at| at + 1);
        let indent: String = self.text[start..].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        format!("\n{indent}")
    }

    /// Puts what is in the block after `else` in its place.
    fn unwrap(&self, node: Node, other: Node, block: Node) -> Vec<csharp::Change> {
        let indent = self.line_start(node);
        let inside = &self.text[block.start_byte() + 1..block.end_byte() - 1];
        let least = inside
            .lines()
            .skip(1)
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.len() - line.trim_start().len())
            .min()
            .unwrap_or(0);
        let mut text = String::new();
        for line in inside.trim_end().lines().skip_while(|line| line.trim().is_empty()) {
            let cut = least.min(line.len() - line.trim_start().len());
            if line.trim().is_empty() { text.push('\n') } else { text.extend([indent.as_str(), &line[cut..]]) }
        }
        let start = self.text[..other.start_byte()].trim_end().len();
        vec![(start..block.end_byte(), text)]
    }

    fn jump(&mut self, node: Node<'a>) {
        let Some(block) = node.parent().filter(|parent| parent.kind() == "block") else { return };
        let last = kids(block).into_iter().rfind(|kid| kid.kind() != "comment") == Some(node);
        let Some(of) = block.parent().filter(|_| last && node.named_child_count() == 0) else { return };
        let ends = if node.kind() == "return_statement" {
            let nothing = |field| of.child_by_field_name(field).is_some_and(|kind| self.say(kind) == "void");
            of.kind() == "constructor_declaration" || nothing("returns") || nothing("type")
        } else {
            matches!(of.kind(), "foreach_statement" | "for_statement" | "while_statement" | "do_statement")
        };
        if ends {
            let remedy = self.without("Remove the redundant jump", node.byte_range());
            self.add("RedundantJumpStatement", node.byte_range(), "Jump is redundant, as this ends here anyway", remedy);
        }
    }

    fn interpolation(&mut self, node: Node<'a>) {
        let said = self.say(node);
        // Only plain ones: what becomes a FormattableString looks the same.
        let Some(rest) = said.strip_prefix('$') else { return };
        if child(node, "interpolation").is_some() || rest.starts_with('$') || rest.starts_with("\"\"\"") {
            return;
        }
        let plain = rest.replace("{{", "{").replace("}}", "}");
        let remedy = Remedy::Edit("Remove the redundant '$'".into(), vec![(node.byte_range(), plain)]);
        let dollar = node.start_byte()..node.start_byte() + 1;
        self.add("RedundantStringInterpolation", dollar, "String has nothing to fill in", Some(remedy));
    }

    /// Whether looking at it twice gives the same: no calls or changes.
    fn is_still(&self, node: Node) -> bool {
        match node.kind() {
            "identifier" | "this" | "this_expression" | "base_expression" => true,
            "member_access_expression" | "parenthesized_expression" => kids(node).into_iter().all(|kid| self.is_still(kid)),
            _ => false,
        }
    }

    fn comparison(&mut self, node: Node<'a>) {
        let part = |name| node.child_by_field_name(name);
        let (Some(left), Some(right), Some(sign)) = (part("left"), part("right"), part("operator")) else { return };
        let sign = self.say(sign);
        if matches!(sign, "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||")
            && self.say(left) == self.say(right)
            && self.is_still(left)
        {
            self.add("EqualExpressionComparison", node.byte_range(), format!("Both sides of '{sign}' are the same"), None);
        }
        let fraction = |side: Node| {
            let digits = self.say(side).to_lowercase().replace('_', "");
            side.kind() == "real_literal"
                && !digits.ends_with('m')
                && digits.trim_end_matches(['f', 'd']).parse().is_ok_and(|value: f64| value.fract() != 0.)
        };
        if matches!(sign, "==" | "!=") && (fraction(left) || fraction(right)) {
            let message = "Comparison of fractions by '=='; rounding can make them differ";
            self.add("CompareOfFloatsByEqualityOperator", node.byte_range(), message.replace("==", sign), None);
        }
    }

    fn negation(&mut self, node: Node<'a>) {
        let Some(of) = self.say(node).starts_with('!').then(|| node.named_child(0)).flatten() else { return };
        if of.kind() == "prefix_unary_expression" && self.say(of).starts_with('!') {
            if let Some(inner) = of.named_child(0) {
                let remedy = Remedy::Edit("Remove the double negation".into(), vec![(node.start_byte()..inner.start_byte(), String::new())]);
                self.add("DoubleNegationOperator", node.start_byte()..inner.start_byte(), "Double negation is redundant", Some(remedy));
            }
            return;
        }
        let Some(inner) = (of.kind() == "parenthesized_expression").then(|| of.named_child(0)).flatten() else { return };
        let Some(sign) = inner.child_by_field_name("operator").filter(|_| inner.kind() == "binary_expression") else { return };
        let other = match self.say(sign) {
            "==" => "!=",
            "!=" => "==",
            _ => return,
        };
        let turned = format!(
            "{}{other}{}",
            &self.text[inner.start_byte()..sign.start_byte()],
            &self.text[sign.end_byte()..inner.end_byte()],
        );
        // The parentheses stay where something binds closer.
        let bound = node.parent().is_some_and(|parent| match parent.kind() {
            "binary_expression" => {
                parent.child_by_field_name("operator").is_none_or(|sign| !matches!(self.say(sign), "&&" | "||"))
            }
            "prefix_unary_expression" | "cast_expression" | "is_pattern_expression" | "is_expression" | "await_expression" => true,
            _ => false,
        });
        let turned = if bound { format!("({turned})") } else { turned };
        let remedy = Remedy::Edit(format!("Use '{other}'"), vec![(node.byte_range(), turned)]);
        self.add("NegativeEqualityExpression", node.byte_range(), format!("Negated comparison can be written with '{other}'"), Some(remedy));
    }

    fn call(&mut self, node: Node<'a>) {
        let Some(function) = node.child_by_field_name("function") else { return };
        let name = match function.kind() {
            "identifier" => function,
            "member_access_expression" if self.say(function).starts_with("this.") => {
                let Some(name) = function.child_by_field_name("name") else { return };
                name
            }
            _ => return,
        };
        // A lambda or local function may run later.
        let of = around(node, |node| {
            node.kind().ends_with("_declaration") || node.kind() == "lambda_expression" || node.kind() == "local_function_statement"
        });
        let Some(of) = of.filter(|of| of.kind() == "constructor_declaration" && !self.has(*of, "static")) else { return };
        let Some(list) = around(of, |node| node.kind() == "declaration_list") else { return };
        let sealed = list.parent().is_none_or(|class| self.has(class, "sealed"));
        let open = kids(list).into_iter().any(|member| {
            member.kind() == "method_declaration"
                && (self.has(member, "virtual") || self.has(member, "abstract"))
                && member.child_by_field_name("name").is_some_and(|its| self.say(its) == self.say(name))
        });
        if open && !sealed {
            let message = "Virtual member is called before the constructor of a derived class has run";
            self.add("VirtualMemberCallInConstructor", name.byte_range(), message, None);
        }
    }

    /// Looks at an identifier where it is declared.
    fn name(&mut self, node: Node<'a>) {
        let Some(of) = node.parent().filter(|of| of.child_by_field_name("name") == Some(node)) else { return };
        let name = self.say(node).trim_start_matches('@');
        if name.trim_matches('_').is_empty() {
            return;
        }
        let private = |of: Node| {
            !["public", "protected", "internal"].iter().any(|word| self.has(of, word))
                && around(of, is_type).is_none_or(|of| of.kind() != "interface_declaration")
        };
        let holder = around(node, |of| {
            matches!(
                of.kind(),
                "field_declaration" | "event_field_declaration" | "local_declaration_statement" | "for_statement" | "using_statement"
                    | "fixed_statement"
            )
        });
        let attributed = child(of, "attribute_list").is_some();
        let (what, wanted) = match of.kind() {
            "class_declaration" | "struct_declaration" | "record_declaration" | "enum_declaration" | "delegate_declaration" => {
                ("Type", pascal(name))
            }
            "interface_declaration" => ("Interface", prefixed('I', name)),
            "type_parameter" => ("Type parameter", prefixed('T', name)),
            // Foreign functions are called what they are called.
            "method_declaration" if self.has(of, "extern") || self.has(of, "override") || attributed => return,
            "property_declaration" if self.has(of, "override") || attributed => return,
            _ if child(of, "explicit_interface_specifier").is_some() => return,
            "method_declaration" => ("Method", pascal(name)),
            "property_declaration" | "event_declaration" => ("Property", pascal(name)),
            "local_function_statement" => ("Local function", pascal(name)),
            "enum_member_declaration" => ("Enum member", pascal(name)),
            "parameter" => {
                let record = of.parent().and_then(|list| list.parent()).is_some_and(|of| of.kind() == "record_declaration");
                if record { ("Property", pascal(name)) } else { ("Parameter", camel(name)) }
            }
            "variable_declarator" => match holder {
                Some(field) if field.kind() == "field_declaration" => {
                    let fixed = self.has(field, "const") || self.has(field, "static") && self.has(field, "readonly");
                    if child(field, "attribute_list").is_some() {
                        return;
                    } else if fixed || !private(field) {
                        ("Field", pascal(name))
                    } else {
                        ("Private field", format!("_{}", camel(name)))
                    }
                }
                Some(event) if event.kind() == "event_field_declaration" => ("Event", pascal(name)),
                Some(local) => {
                    if self.has(local, "const") && name.starts_with(char::is_uppercase) {
                        return;
                    }
                    ("Local variable", camel(name))
                }
                None => return,
            },
            _ => return,
        };
        if name != wanted {
            let message = format!("{what} is called '{name}', which does not follow the usual style: '{wanted}'");
            self.add("InconsistentNaming", node.byte_range(), message, Some(Remedy::Rename(wanted)));
        }
        self.hides(node, of);
    }

    fn hides(&mut self, node: Node<'a>, of: Node<'a>) {
        let id = match of.kind() {
            "parameter" => "ParameterHidesMember",
            "variable_declarator" if around(of, |of| of.kind() == "local_declaration_statement").is_some() => "LocalVariableHidesMember",
            _ => return,
        };
        let owner = around(of, |of| of.kind().ends_with("_declaration") && of.kind() != "variable_declaration");
        // Constructors take what they keep, and static code sees no fields.
        let Some(owner) = owner.filter(|of| of.kind() == "method_declaration") else { return };
        let still = self.has(owner, "static");
        let Some(list) = around(owner, |node| node.kind() == "declaration_list") else { return };
        let name = self.say(node);
        let hidden = kids(list).into_iter().any(|member| {
            matches!(member.kind(), "field_declaration" | "property_declaration")
                && (!still || self.has(member, "static") || self.has(member, "const"))
                && declared(member).into_iter().any(|its| self.say(its) == name)
        });
        if hidden {
            let what = if of.kind() == "parameter" { "Parameter" } else { "Local variable" };
            self.add(id, node.byte_range(), format!("{what} '{name}' hides a member with the same name"), None);
        }
    }
}

/// The names that a member declares.
fn declared(member: Node) -> Vec<Node> {
    if let Some(name) = member.child_by_field_name("name") {
        return vec![name];
    }
    let Some(variables) = child(member, "variable_declaration") else { return Vec::new() };
    kids(variables).into_iter().filter_map(|one| one.child_by_field_name("name")).collect()
}

fn words(name: &str) -> Vec<String> {
    let shouted = name.chars().any(char::is_alphabetic) && !name.chars().any(char::is_lowercase) && name.contains('_');
    let name = if shouted { name.to_lowercase() } else { name.to_string() };
    name.split('_').filter(|word| !word.is_empty()).map(String::from).collect()
}

fn cased(word: &str, upper: bool) -> String {
    let mut chars = word.chars();
    let first = chars.next().map(|c| if upper { c.to_uppercase().to_string() } else { c.to_lowercase().to_string() });
    first.into_iter().chain([chars.as_str().to_string()]).collect()
}

/// `SomeName`.
fn pascal(name: &str) -> String {
    let words = words(name);
    // Two numbers must not become one.
    let mut all = String::new();
    for word in &words {
        if all.ends_with(|c: char| c.is_ascii_digit()) && word.starts_with(|c: char| c.is_ascii_digit()) {
            all.push('_');
        }
        all += &cased(word, true);
    }
    all
}

/// `someName`.
fn camel(name: &str) -> String {
    let name = pascal(name);
    // `URL` becomes `url`, `IOStream` becomes `ioStream`.
    let large = name.chars().take_while(|c| c.is_uppercase()).count();
    if large == name.chars().count() {
        return name.to_lowercase();
    }
    let small = if large > 1 { large - 1 } else { 1 };
    name.chars().enumerate().map(|(at, c)| if at < small { c.to_lowercase().next().unwrap_or(c) } else { c }).collect()
}

fn prefixed(with: char, name: &str) -> String {
    let own = name.strip_prefix(with).is_some_and(|rest| rest.is_empty() || !rest.starts_with(char::is_lowercase));
    if own { pascal(name) } else { format!("{with}{}", pascal(name)) }
}

/// What is declared and mentioned nowhere else in a solution. A name counts
/// as used wherever it stands, also in a comment: this rather says too little.
pub fn unused(files: &[(PathBuf, String)], own: &Strengths) -> HashMap<PathBuf, Vec<Finding>> {
    let mut seen = HashMap::<&str, usize>::new();
    for (_, text) in files {
        for word in text.split(|c: char| !csharp::is_word(c)).filter(|word| !word.is_empty()) {
            *seen.entry(word).or_default() += 1;
        }
    }
    let mut all = HashMap::new();
    for (path, text) in files.iter().filter(|(path, text)| path.extension().is_some_and(|e| e == "cs") && !generated(text)) {
        let Some(tree) = parse(text) else { continue };
        let mut look = Look { text, own, found: Vec::new() };
        let mut waiting = vec![tree.root_node()];
        while let Some(node) = waiting.pop() {
            waiting.extend(kids(node).into_iter().filter(|kid| kid.kind() != "block"));
            let member = matches!(node.kind(), "method_declaration" | "property_declaration" | "field_declaration" | "event_field_declaration");
            if !member && !is_type(node) || node.has_error() || child(node, "attribute_list").is_some() {
                continue;
            }
            let of = around(node, is_type);
            let public = ["public", "internal", "protected"].iter().any(|word| look.has(node, word));
            if member {
                // Something outside the solution may ask for these.
                let asked = ["override", "extern"].iter().any(|word| look.has(node, word))
                    || child(node, "explicit_interface_specifier").is_some()
                    || of.is_none_or(|of| child(of, "base_list").is_some() || child(of, "attribute_list").is_some());
                // Roslyn sees to private ones.
                if asked || !public {
                    continue;
                }
            }
            let list = child(node, "declaration_list");
            let inside: Vec<Node> = list.map(kids).unwrap_or_default();
            let makers: HashSet<usize> = inside
                .iter()
                .filter(|kid| matches!(kid.kind(), "constructor_declaration" | "destructor_declaration"))
                .map(|kid| kid.id())
                .collect();
            if !member {
                // Found by its attributes, its members or its base type.
                let known = inside.iter().any(|kid| {
                    child(*kid, "attribute_list").is_some()
                        || kid.kind() == "method_declaration"
                            && (kid.child_by_field_name("name").is_some_and(|name| look.say(name) == "Main")
                                || kid.child_by_field_name("parameters").is_some_and(|list| look.say(list)[1..].trim_start().starts_with("this ")))
                });
                if known || child(node, "base_list").is_some() || look.has(node, "partial") {
                    continue;
                }
            }
            for name in declared(node) {
                let said = look.say(name);
                if said == "Main" || seen.get(said).copied().unwrap_or(0) != 1 + makers.len() {
                    continue;
                }
                let (id, what) = if member { ("UnusedMember.Global", "Member") } else { ("UnusedType.Global", "Type") };
                look.add(id, name.byte_range(), format!("{what} '{said}' is used nowhere in the solution"), None);
            }
        }
        let quiet = Quiet::read(text);
        look.found.retain(|one| !quiet.covers(one.id, line(text, one.at.start)));
        if !look.found.is_empty() {
            all.insert(path.clone(), look.found);
        }
    }
    all
}

/// What can be done about what was found at a place, as a server would offer it.
pub fn fixes(text: &Rope, uri: &str, range: &Range<usize>, own: &Strengths) -> Vec<Value> {
    let said = text.to_string();
    let found = inspect(&said, own);
    let edit = |changes: &[csharp::Change]| {
        let edits: Vec<Value> = changes
            .iter()
            .map(|(range, new)| {
                let range = lsp_types::Range::new(csharp::to_utf16(text, range.start), csharp::to_utf16(text, range.end));
                json!({ "range": range, "newText": new })
            })
            .collect();
        json!({ "documentChanges": [{ "textDocument": { "uri": uri }, "edits": edits }] })
    };
    let mut all = Vec::new();
    let mut quiet = Vec::new();
    for one in found.iter().filter(|one| one.at.start <= range.end && range.start <= one.at.end) {
        match &one.remedy {
            Some(Remedy::Edit(title, changes)) => {
                all.push(json!({ "title": title, "kind": "quickfix", "edit": edit(changes) }));
                let every = together(&found, |other| other.id == one.id);
                if found.iter().filter(|other| other.id == one.id).count() > 1 {
                    let title = format!("{title} everywhere in the file");
                    all.push(json!({ "title": title, "kind": "quickfix", "edit": edit(&every) }));
                }
            }
            Some(Remedy::Rename(name)) => {
                let title = format!("Rename to '{name}'");
                all.push(json!({ "title": title, "kind": "quickfix", "rename": name, "at": one.at.start }));
            }
            None => {}
        }
        let start = said[..one.at.start].rfind('\n').map_or(0, |at| at + 1);
        let indent: String = said[start..].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let comment = format!("{indent}// ReSharper disable once {}\n", one.id);
        quiet.push(json!({ "title": format!("Disable “{}” once", one.id), "edit": edit(&[(start..start, comment)]) }));
    }
    all.extend(quiet);
    all
}

/// The changes of several remedies that do not get in each other's way.
pub fn together(found: &[Finding], fits: impl Fn(&Finding) -> bool) -> Vec<csharp::Change> {
    let mut all = Vec::<csharp::Change>::new();
    for one in found.iter().filter(|one| fits(one)) {
        let Some(Remedy::Edit(_, changes)) = &one.remedy else { continue };
        if changes.iter().all(|(new, _)| all.iter().all(|(old, _)| new.end <= old.start || old.end <= new.start)) {
            all.extend(changes.iter().cloned());
        }
    }
    all.sort_by_key(|(range, _)| range.start);
    all
}

#[cfg(test)]
mod tests {
    use super::{Remedy, Strength, Strengths, camel, inspect, pascal, together, unused};
    use crate::csharp;
    use std::path::PathBuf;

    fn ids(text: &str) -> Vec<&'static str> {
        inspect(text, &Strengths::new()).into_iter().map(|one| one.id).collect()
    }

    /// The text after everything found is mended.
    fn mended(text: &str) -> String {
        let found = inspect(text, &Strengths::new());
        csharp::apply(text, &together(&found, |_| true))
    }

    #[test]
    fn finds_what_does_nothing() {
        let text = "class A : B\n{\n    public A() : base()\n    {\n    }\n\n    ~A() { }\n\n    void Go()\n    {\n        ;\n        foreach (var x in y)\n        {\n            Do(x);\n            continue;\n        }\n        return;\n    }\n}\n\nnamespace N { }\n";
        assert_eq!(
            ids(text),
            ["EmptyConstructor", "RedundantBaseConstructorCall", "EmptyDestructor", "EmptyStatement", "RedundantJumpStatement", "RedundantJumpStatement", "EmptyNamespace"]
        );
        let text = "class A\n{\n    void Go()\n    {\n        ;\n        foreach (var x in y)\n        {\n            Do(x);\n            continue;\n        }\n        return;\n    }\n}\n";
        assert_eq!(mended(text), "class A\n{\n    void Go()\n    {\n        foreach (var x in y)\n        {\n            Do(x);\n        }\n    }\n}\n");
        // These do something.
        assert!(ids("class A { public A() { } public A(int x) { } int Go() { return 1; } void Wait() { while (Busy()) ; } }").is_empty());
        assert!(ids("class A { protected A() { } } partial class C { public C() { } }").is_empty());
    }

    #[test]
    fn finds_what_catches_too_much() {
        let text = "class A { void Go() { try { X(); } catch { } try { X(); } catch (IOException) { } try { X(); } catch (Exception e) { throw; } finally { } } }";
        assert_eq!(ids(text), ["EmptyGeneralCatchClause", "RedundantCatchClause", "RedundantEmptyFinallyBlock"]);
        assert!(ids("class A { void Go() { try { X(); } catch { /* it may be gone */ } } }").is_empty());
    }

    #[test]
    fn simplifies_expressions() {
        assert_eq!(mended("class A { bool B => !(a == b) && !!c; }"), "class A { bool B => a != b && c; }");
        assert_eq!(mended("class A { bool B => !(a != b) == c; }"), "class A { bool B => (a == b) == c; }");
        assert_eq!(mended("class A { string B => $\"{{x}}\" + $\"{y}\"; }"), "class A { string B => \"{x}\" + $\"{y}\"; }");
        assert_eq!(mended("[Serializable()] class A { }"), "[Serializable] class A { }");
        assert_eq!(ids("class A { bool B => a.b == a.b || F() == F() || x == 0.1 || x == 1.0 || y == 0.1m; }"), ["EqualExpressionComparison", "CompareOfFloatsByEqualityOperator"]);
        assert_eq!(ids("class A { int B => a ? 1 : 1; }"), ["ConditionalTernaryEqualBranch"]);
    }

    #[test]
    fn takes_an_else_away() {
        let text = "class A\n{\n    int Go(bool a)\n    {\n        if (a)\n        {\n            return 1;\n        }\n        else\n        {\n            Do();\n\n            return 2;\n        }\n    }\n}\n";
        assert_eq!(
            mended(text),
            "class A\n{\n    int Go(bool a)\n    {\n        if (a)\n        {\n            return 1;\n        }\n        Do();\n\n        return 2;\n    }\n}\n"
        );
        // Its variables could be in the way of others.
        let text = "class A { int Go(bool a) { if (a) return 1; else { int x = 2; return x; } } }";
        let found = inspect(text, &Strengths::new());
        assert_eq!((found[0].id, &found[0].remedy), ("RedundantIfElseBlock", &None));
    }

    #[test]
    fn knows_the_usual_names() {
        assert_eq!((pascal("some_name"), pascal("MAX_SIZE"), pascal("v1_2")), ("SomeName".into(), "MaxSize".into(), "V1_2".into()));
        assert_eq!((camel("URL"), camel("IOStream"), camel("Name")), ("url".into(), "ioStream".into(), "name".into()));
        let text = "class user { int Count; public int size; const int MAX = 1; static readonly int one = 1; void go(int Size) { var Local = 1; } int _fine; [Fact] public void it_works() { } } interface Shape { } class List<Item> { } record Point(int X);";
        let named: Vec<_> = inspect(text, &Strengths::new())
            .into_iter()
            .filter_map(|one| match one.remedy {
                Some(Remedy::Rename(name)) => Some(name),
                _ => None,
            })
            .collect();
        assert_eq!(named, ["User", "_count", "Size", "One", "Go", "size", "local", "IShape", "TItem"]);
    }

    #[test]
    fn finds_what_goes_wrong_later() {
        let text = "class A<T> { static int _count; int _x; public A() { Go(); Later(() => Go()); } protected virtual void Go() { lock (this) { } } async void Run(int _x) { } async void Clicked(object s, EventArgs e) { } }";
        assert_eq!(ids(text), ["StaticMemberInGenericType", "VirtualMemberCallInConstructor", "LockOnThis", "AsyncVoidMethod", "InconsistentNaming", "ParameterHidesMember"]);
    }

    #[test]
    fn comments_and_settings_turn_it_off() {
        let once = "class A\n{\n    void Go()\n    {\n        // ReSharper disable once EmptyStatement\n        ;\n        ;\n    }\n}\n";
        assert_eq!(ids(once).len(), 1);
        let part = "// ReSharper disable InconsistentNaming\nclass a { }\n// ReSharper restore InconsistentNaming\nclass b { }\n";
        assert_eq!(ids(part).len(), 1);
        assert!(ids("// ReSharper disable All\nclass a { }\n").is_empty());
        assert!(ids("// <auto-generated/>\nclass a { }\n").is_empty());
        let off = Strengths::from([("InconsistentNaming".to_string(), Strength::Off)]);
        assert!(inspect("class a { }", &off).is_empty());
    }

    #[test]
    fn finds_what_nobody_uses() {
        let file = |name: &str, text: &str| (PathBuf::from(name), text.to_string());
        let files = [
            file("a.cs", "public class Used { public Used() { } public int Seen; public int Never { get; set; } private int hidden; }"),
            file("b.cs", "class Lonely { public Lonely() { } } class Program { static void Main() => new Used().Seen++; } class Page : Base { public void OnGet() { } }"),
            file("c.razor", "@bound"),
            file("d.cs", "class Model { public int bound; } static class Tools { public static int Twice(this int x) => x; } [Fact] class T { public void Works() { } } class Use { Model m; }"),
        ];
        let found = unused(&files, &Strengths::new());
        let names = |path: &str| -> Vec<&str> {
            let (_, text) = files.iter().find(|(own, _)| own.as_os_str() == path).unwrap();
            let mut all = found.get(&PathBuf::from(path)).cloned().unwrap_or_default();
            all.sort_by_key(|one| one.at.start);
            all.into_iter().map(|one| &text[one.at]).collect()
        };
        assert_eq!(names("a.cs"), ["Never"]);
        assert_eq!(names("b.cs"), ["Lonely"]);
        assert_eq!(names("d.cs"), ["Twice", "Use"]);
    }
}
