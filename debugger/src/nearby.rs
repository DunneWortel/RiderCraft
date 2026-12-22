//! Finds the variables a piece of C# mentions, to show their values beside it.

use tree_sitter::{Node, Parser};

/// The names in the innermost function around `row`, each with its row, down
/// to `row` itself. Rows are 0-based. Some may be no variables.
pub fn names(text: &str, row: usize) -> Vec<(usize, String)> {
    let mut parser = Parser::new();
    if parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(text, None) else { return Vec::new() };
    let mut around = tree.root_node();
    let mut next = Some(around);
    while let Some(node) = next {
        if is_function(node) {
            around = node;
        }
        let mut cursor = node.walk();
        // Of several on the row, the one that is the statement.
        next = node.named_children(&mut cursor).find(|child| {
            let (start, end) = (child.start_position().row, child.end_position().row);
            start <= row && row <= end && (start < row || !is_function(*child))
        });
    }
    let mut found = Vec::new();
    let mut stack = vec![around];
    while let Some(node) = stack.pop() {
        let at = node.start_position().row;
        if at > row || node != around && (is_function(node) || is_type(node)) {
            continue;
        }
        if node.kind() == "identifier" && is_variable(node, row) {
            let name = text[node.byte_range()].trim_start_matches('@').to_string();
            if !found.contains(&(at, name.clone())) {
                found.push((at, name));
            }
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
    }
    found
}

fn is_function(node: Node) -> bool {
    matches!(
        node.kind(),
        "method_declaration"
            | "constructor_declaration"
            | "destructor_declaration"
            | "operator_declaration"
            | "conversion_operator_declaration"
            | "local_function_statement"
            | "accessor_declaration"
            | "lambda_expression"
            | "anonymous_method_expression"
    )
}

fn is_type(node: Node) -> bool {
    matches!(
        node.kind(),
        "class_declaration"
            | "struct_declaration"
            | "record_declaration"
            | "interface_declaration"
            | "enum_declaration"
    )
}

fn is_variable(node: Node, row: usize) -> bool {
    let Some(parent) = node.parent() else { return false };
    let is = |field: &str| parent.child_by_field_name(field) == Some(node);
    match parent.kind() {
        "member_access_expression" | "member_binding_expression" => !is("name"),
        "variable_declaration" => !is("type"),
        "parameter" => !is("type"),
        "method_declaration" | "local_function_statement" | "generic_name" | "qualified_name" => false,
        "invocation_expression" => !is("function"),
        "object_creation_expression" => !is("type"),
        // What this very line is about to set has no value yet.
        "variable_declarator" => !is("name") || node.start_position().row < row,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::names;

    fn shown(text: &str, row: usize) -> String {
        names(text, row).iter().map(|(row, name)| format!("{row}:{name}")).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn variables_are_found_down_to_the_line() {
        let text = "class A\n{\n  int M(int a, List<int> b)\n  {\n    var sum = a + b.Count;\n    foreach (var x in b)\n      sum += Twice(x);\n    var end = sum;\n    return end;\n  }\n}\n";
        assert_eq!(shown(text, 7), "2:a 2:b 4:sum 4:a 4:b 5:x 5:b 6:sum 6:x 7:sum");
        assert_eq!(shown(text, 4), "2:a 2:b 4:a 4:b");
    }

    #[test]
    fn functions_keep_to_themselves() {
        let text = "var a = 1;\nint Inner(int b)\n{\n  var c = b;\n  return c;\n}\nvar d = a;\nd++;\n";
        assert_eq!(shown(text, 4), "1:b 3:c 3:b 4:c");
        assert_eq!(shown(text, 7), "0:a 6:d 6:a 7:d");
    }
}
