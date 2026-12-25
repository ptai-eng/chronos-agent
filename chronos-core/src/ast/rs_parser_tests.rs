use super::*;

const SAMPLE_RS: &str = r#"
use std::collections::HashMap;

pub struct UserService {
    db: HashMap<u64, String>,
}

impl UserService {
    pub fn new() -> Self {
        Self { db: HashMap::new() }
    }

    pub async fn get_user(&self, id: u64) -> Option<&String> {
        self.db.get(&id)
    }
}

pub fn process_order(id: u64) -> bool {
    id > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_process_order() {
        assert!(process_order(1));
    }
}
"#;

#[test]
fn test_rust_parser_functions_structs_and_tests() {
    let mut parser = RustParser::new().expect("parser init");
    let module = parser.parse_str(SAMPLE_RS, Path::new("test.rs")).expect("parse");
    let fn_names: Vec<&str> = module.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(fn_names.contains(&"process_order"), "missing process_order: {:?}", fn_names);
    assert!(module.classes.iter().any(|c| c.name == "UserService"));
    assert!(!module.test_cases.is_empty());
    assert!(module.struct_fields.contains(&("UserService".into(), "db".into(), "HashMap".into())));
}

#[test]
fn test_rust_impl_methods_preserve_distinct_node_ids_and_caller_ids() {
    let src = r#"
pub struct Alpha<T>(T);
pub struct Beta;

impl<T> Alpha<T> {
    pub fn new(v: T) -> Self { alpha_init(); Self(v) }
    pub fn execute(&self) -> i32 { 1 }
}

impl Beta {
    pub fn new() -> Self { beta_init(); Beta }
}
"#;
    let mut parser = RustParser::new().unwrap();
    let parsed = parser.parse_str(src, Path::new("engine.rs")).unwrap();
    let c_alpha = parsed.call_refs.iter().find(|c| c.callee_name == "alpha_init").unwrap();
    let c_beta = parsed.call_refs.iter().find(|c| c.callee_name == "beta_init").unwrap();
    assert_ne!(c_alpha.caller_id, c_beta.caller_id);
    assert_eq!(c_alpha.caller_name, "engine::Alpha::new");
    assert_eq!(c_beta.caller_name, "engine::Beta::new");

    let mut graph = crate::graph::schema::ChronosGraph::new();
    graph.ingest_parsed_module(&parsed);
    assert_eq!(graph.resolve_symbols("new", None).len(), 2);
    assert_eq!(graph.resolve_symbols("Alpha/*", None).len(), 2);
}

#[test]
fn test_rust_multiline_chain_and_turbofish() {
    let src = r#"
fn pipeline(items: &Vec<i32>, svc: &Arc<Box<OrderService>>) {
    let local = OrderService::new();
    let wrapped: Arc<Mutex<OrderService>> = make_locked();
    for _ in items {
        svc
            .validate::<Vec<u8>>()
            .commit();
        foo::<Vec<u8>>();
        items.iter().collect::<Vec<_>>();
    }
    let _ = (local, wrapped);
}
"#;
    let mut parser = RustParser::new().unwrap();
    let parsed = parser.parse_str(src, Path::new("pipe.rs")).unwrap();

    let validate = parsed.call_refs.iter().find(|c| c.callee_name == "validate").unwrap();
    let commit = parsed.call_refs.iter().find(|c| c.callee_name == "commit").unwrap();
    let foo = parsed.call_refs.iter().find(|c| c.callee_name == "foo").unwrap();
    let collect = parsed.call_refs.iter().find(|c| c.callee_name == "collect").unwrap();

    assert_eq!(validate.call_site_line, 7);
    assert_eq!(validate.qualifier.as_deref(), Some("svc"));
    assert_eq!(validate.call_kind, CallKind::Method);
    assert_eq!(validate.enclosing_loop_depth, 1);
    assert_eq!(commit.call_site_line, 8);
    assert_eq!(foo.call_site_line, 9);
    assert_eq!(foo.call_kind, CallKind::Free);
    assert_eq!(collect.call_site_line, 10);
    assert_eq!(collect.call_kind, CallKind::Method);

    // Transparent derefs unwrapped, containers preserved
    let fn_id = validate.caller_id.as_ref().unwrap();
    assert!(parsed.local_types.contains(&(fn_id.clone(), "items".into(), "Vec".into())));
    assert!(parsed.local_types.contains(&(fn_id.clone(), "svc".into(), "OrderService".into())));
    assert!(parsed.local_types.contains(&(fn_id.clone(), "local".into(), "OrderService".into())));
    assert!(parsed.local_types.contains(&(fn_id.clone(), "wrapped".into(), "Mutex".into())));
}

#[test]
fn test_rust_nested_use_declaration_ast_walker() {
    let src = r#"
pub(crate) use crate::a::{b::C, d as E, self, sub::*};
"#;
    let mut parser = RustParser::new().unwrap();
    let parsed = parser.parse_str(src, Path::new("imports.rs")).unwrap();

    let mod_b = parsed.import_refs.iter().find(|i| i.source_module == "crate::a::b").unwrap();
    assert_eq!(mod_b.imported_names, vec!["C"]);
    let mod_a = parsed.import_refs.iter().find(|i| i.source_module == "crate::a").unwrap();
    assert!(mod_a.imported_names.contains(&"d".to_string()));
    assert!(mod_a.imported_names.contains(&"E".to_string()));
    assert!(mod_a.imported_names.contains(&"a".to_string()));
    let mod_sub = parsed.import_refs.iter().find(|i| i.source_module == "crate::a::sub").unwrap();
    assert_eq!(mod_sub.imported_names, vec!["*"]);
}

#[test]
fn test_rust_macro_token_filtering_and_testcase_vs_helper() {
    let src = r#"
#[derive(Debug)]
struct Item { x: i32 }

#[cfg(test)]
mod tests {
    fn make_fixture() -> i32 { 42 }

    #[test]
    fn verifies_macro_filtering() {
        let msg = format!("bad {}", ignored_in_format(1));
        assert!(real_macro_call(make_fixture()));
        assert_eq!(Item { x: 1 }.x, arr[0]);
        let _ = msg;
    }
}

mod production_after_tests {
    pub fn prod_fn() -> i32 { 7 }
    pub fn test_named_prod_fn() -> i32 { 8 }
}
"#;
    let mut parser = RustParser::new().unwrap();
    let parsed = parser.parse_str(src, Path::new("filter.rs")).unwrap();

    // Helper inside #[cfg(test)] and fns in subsequent sibling mod are Functions, not TestCases
    let fn_names: Vec<&str> = parsed.functions.iter().map(|f| f.name.as_str()).collect();
    let test_names: Vec<&str> = parsed.test_cases.iter().map(|t| t.name.as_str()).collect();
    assert!(fn_names.contains(&"make_fixture"), "helper should be Function: {:?}", fn_names);
    assert!(fn_names.contains(&"prod_fn"), "later sibling mod should not inherit cfg(test)");
    assert!(fn_names.contains(&"test_named_prod_fn"), "later sibling mod must not leak cfg(test)");
    assert_eq!(test_names, vec!["verifies_macro_filtering"]);

    // Macro token calls: real_macro_call kept as MacroToken; format!, Struct{}, arr[0], #[derive] skipped
    let callees: Vec<&str> = parsed.call_refs.iter().map(|c| c.callee_name.as_str()).collect();
    assert!(callees.contains(&"real_macro_call"), "got: {:?}", callees);
    assert!(!callees.contains(&"ignored_in_format"), "format! should be skipped: {:?}", callees);
    assert!(!callees.contains(&"Item"), "Struct{{}} should be skipped: {:?}", callees);
    assert!(!callees.contains(&"arr"), "arr[0] should be skipped: {:?}", callees);
    assert!(!callees.contains(&"derive"), "#[derive] should be skipped: {:?}", callees);
    let macro_call = parsed.call_refs.iter().find(|c| c.callee_name == "real_macro_call").unwrap();
    assert_eq!(macro_call.call_kind, CallKind::MacroToken);
}
