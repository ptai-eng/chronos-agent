//! # Cross-Boundary HTTP Route & Client Call Extractor
//!
//! Scans source lines across all 7 language families (with AST-backed line exclusions
//! from `route_guard`) to extract backend route registrations/decorators and outbound
//! client HTTP calls so `ChronosGraph` can stitch Frontend <-> Backend edges.

use crate::ast::ts_parser::{CallKind, CallRef, ParsedModule};
use crate::graph::schema::{ChronosNode, NodeId, NodeKind, SourceLocation};
use std::ops::RangeInclusive;
use std::path::Path;

/// Universal Cross-Boundary HTTP Route & Client Call Extractor across all 7 language families.
///
/// 1. Detects backend route decorators/registrations (`@app.get`, `@router.post`, `#[get]`,
///    `@GetMapping`, `http.HandleFunc`, `r.GET`, `.route(...)`) and tags handler functions
///    with `contract_signature = Some("ROUTE::/path")`.
/// 2. Detects client HTTP invocations (`fetch(...)`, `axios.get/post(...)`, `requests.get/post(...)`,
///    `http.Get/Post(...)`, `client.get/post(...)`) and emits `CallRef { callee_name: "ROUTE::/path" }`
///    so `ChronosGraph` stitches cross-language Frontend <-> Backend edges.
pub fn extract_routes_and_http_calls_from_source(
    file_path: &Path,
    source: &str,
    excluded: &[RangeInclusive<usize>],
    module: &mut ParsedModule,
) {
    let file_str = file_path.to_string_lossy().to_string();
    let is_test_file = crate::ast::route_guard::is_test_path(file_path);

    for (idx, raw_line) in source.lines().enumerate() {
        let line_num = idx + 1;
        if crate::ast::route_guard::is_line_excluded(line_num, excluded) {
            continue;
        }
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("//")
            || (line.starts_with('#') && !line.starts_with("#["))
        {
            continue;
        }

        if !is_test_file {
            // A. Backend Decorator / Attribute Route Definitions
            if is_route_decorator_line(line) {
                if let Some(route_path) = extract_first_route_literal(line) {
                    for func in &mut module.functions {
                        if func.location.start_line >= line_num.saturating_sub(1)
                            && func.location.start_line <= line_num + 5
                        {
                            func.contract_signature = Some(format!("ROUTE::{route_path}"));
                            break;
                        }
                    }
                }
                continue;
            }

            // B. Backend Router Call Registrations (Express, Axum, Gin, Go net/http)
            if is_route_registration_line(line) {
                if let Some(route_path) = extract_first_route_literal(line) {
                    let route_name = format!("ROUTE {route_path}");
                    let route_id = NodeId::new(&file_str, &route_name, &NodeKind::ApiRoute);
                    if !module.api_routes.iter().any(|r| r.id == route_id) {
                        let mut rnode = ChronosNode::new(
                            route_id.clone(),
                            NodeKind::ApiRoute,
                            &route_name,
                            format!("{file_str}::{route_name}"),
                            SourceLocation {
                                file: file_path.to_path_buf(),
                                start_line: line_num,
                                start_col: 0,
                                end_line: line_num,
                                end_col: line.len(),
                                ..SourceLocation::default()
                            },
                        );
                        rnode.contract_signature = Some(format!("ROUTE::{route_path}"));
                        module.api_routes.push(rnode);
                    }
                    for func in &mut module.functions {
                        if line.contains(&func.name) {
                            func.contract_signature = Some(format!("ROUTE::{route_path}"));
                            module.call_refs.push(CallRef {
                                caller_name: route_name.clone(),
                                caller_id: Some(route_id.clone()),
                                callee_name: func.name.clone(),
                                qualifier: None,
                                call_kind: CallKind::Route,
                                call_site_line: line_num,
                                enclosing_loop_depth: 0,
                            });
                        }
                    }
                }
            }
        }

        // C. Client / Frontend Outbound HTTP Calls
        if is_http_client_call_line(line) {
            if let Some(url) = extract_first_route_literal(line) {
                let matched_caller = module
                    .functions
                    .iter()
                    .chain(module.test_cases.iter())
                    .find(|f| f.location.start_line <= line_num && line_num <= f.location.end_line)
                    .map(|f| (f.name.clone(), f.id.clone()));
                let (caller_name, caller_id) = match matched_caller {
                    Some((name, id)) => (name, Some(id)),
                    None => ("<module>".to_string(), None),
                };

                module.call_refs.push(CallRef {
                    caller_name,
                    caller_id,
                    callee_name: format!("ROUTE::{url}"),
                    qualifier: None,
                    call_kind: CallKind::Route,
                    call_site_line: line_num,
                    enclosing_loop_depth: 0,
                });
            }
        }
    }
}

fn is_route_decorator_line(line: &str) -> bool {
    line.starts_with("@app.")
        || line.starts_with("@router.")
        || line.starts_with("@bp.")
        || line.starts_with("@blueprint.")
        || line.starts_with("#[get(")
        || line.starts_with("#[post(")
        || line.starts_with("#[put(")
        || line.starts_with("#[delete(")
        || line.starts_with("#[patch(")
        || line.starts_with("@GetMapping")
        || line.starts_with("@PostMapping")
        || line.starts_with("@PutMapping")
        || line.starts_with("@DeleteMapping")
        || line.starts_with("@RequestMapping")
}

fn is_route_registration_line(line: &str) -> bool {
    line.contains(".route(")
        || line.contains("HandleFunc(")
        || line.contains("app.get(")
        || line.contains("app.post(")
        || line.contains("app.put(")
        || line.contains("app.delete(")
        || line.contains("router.get(")
        || line.contains("router.post(")
        || line.contains(".GET(")
        || line.contains(".POST(")
}

fn is_http_client_call_line(line: &str) -> bool {
    line.contains("fetch(")
        || line.contains("axios.")
        || line.contains("requests.")
        || line.contains("httpx.")
        || line.contains("http.Get(")
        || line.contains("http.Post(")
        || line.contains("client.get(")
        || line.contains("client.post(")
}

/// Extracts the first quoted literal on `line` that looks like an HTTP route path
/// (`/...`) or full URL (`http://...` / `https://...`).
pub fn extract_first_route_literal(line: &str) -> Option<String> {
    for quote in ['"', '\'', '`'] {
        let mut rest = line;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + 1..];
            if let Some(end) = after.find(quote) {
                let candidate = after[..end].trim();
                if candidate.starts_with('/')
                    || candidate.starts_with("http://")
                    || candidate.starts_with("https://")
                {
                    return Some(candidate.to_string());
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_extract_first_route_literal_variants() {
        assert_eq!(
            extract_first_route_literal(r#"app.get("/api/v1/orders", handler)"#),
            Some("/api/v1/orders".to_string())
        );
        assert_eq!(
            extract_first_route_literal("fetch('https://api.example.com/items')"),
            Some("https://api.example.com/items".to_string())
        );
        assert_eq!(
            extract_first_route_literal("axios.post(`/orders/${id}`)"),
            Some("/orders/${id}".to_string())
        );
        assert_eq!(extract_first_route_literal(r#"log("not a route")"#), None);
    }

    #[test]
    fn test_extract_routes_and_client_calls_respects_exclusions() {
        let path = PathBuf::from("src/server.ts");
        let src = r#"
app.get("/orders", listOrders);
// app.post("/ignored-comment", noop);
const fixture = `app.delete("/excluded-multiline", noop)`;
fetch("/api/health");
"#;
        let mut module = ParsedModule::new(path.clone());
        extract_routes_and_http_calls_from_source(
            &path,
            src,
            std::slice::from_ref(&(4..=4)),
            &mut module,
        );

        assert_eq!(module.api_routes.len(), 1);
        assert_eq!(module.api_routes[0].name, "ROUTE /orders");
        assert!(module
            .call_refs
            .iter()
            .any(|c| c.callee_name == "ROUTE::/api/health"));
    }
}
