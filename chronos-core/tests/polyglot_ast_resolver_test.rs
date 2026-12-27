//! Focused integration tests for T7b:
//! - `.tsx` / `.jsx` Tree-sitter TSX parsing
//! - CommonJS `require()` + `module.exports` / `exports.*` extraction & resolution
//! - FastAPI / Flask / Starlette decorated route callable identity + `Exposes` metadata
//! - `package.json` / `pyproject.toml` workspace root detection & external call filtering
//! - Resolver non-double-counting & deterministic ordering (Gate G4)

use chronos_core::ast::{
    py_parser::PythonParser,
    ts_parser::TypeScriptParser,
    LanguageDispatcher,
};
use chronos_core::blast_radius::ImpactAnalyzer;
use chronos_core::graph::schema::{ChronosGraph, EdgeKind, NodeKind};
use std::path::{Path, PathBuf};

#[test]
fn tsx_and_jsx_parsing_extracts_components_generics_and_nested_calls() {
    let mut parser = TypeScriptParser::new().expect("TS parser init");

    let tsx_src = r#"
import { formatTitle } from './format';

interface CardProps {
    title: string;
}

const DataList = <T,>(items: T[]) => {
    return (
        <section className="list">
            {items.map((item) => <Card key={String(item)} title={formatTitle(item)} />)}
        </section>
    );
};

export function Dashboard(props: CardProps) {
    return (
        <main>
            <DataList items={[props.title]} />
            <button onClick={() => handleSelect(props.title)}>Open</button>
        </main>
    );
}

function handleSelect(label: string) {
    return formatTitle(label);
}
"#;

    let jsx_src = r#"
function renderHeader(title) {
    return <h1>{title}</h1>;
}

export function Modal(props) {
    return <div className="modal">{renderHeader(props.title)}</div>;
}
"#;

    let tsx_mod = parser
        .parse_source(Path::new("src/components/Dashboard.tsx"), tsx_src)
        .expect("parse tsx");
    let tsx_fn_names: Vec<&str> = tsx_mod.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(tsx_fn_names.contains(&"DataList"), "Missing DataList arrow component: {tsx_fn_names:?}");
    assert!(tsx_fn_names.contains(&"Dashboard"), "Missing Dashboard component: {tsx_fn_names:?}");
    assert!(tsx_fn_names.contains(&"handleSelect"), "Missing handleSelect: {tsx_fn_names:?}");
    assert!(
        tsx_mod
            .call_refs
            .iter()
            .any(|c| c.caller_name == "DataList" && c.callee_name == "formatTitle"),
        "Expected DataList -> formatTitle call inside JSX expression"
    );
    assert!(
        tsx_mod
            .call_refs
            .iter()
            .any(|c| c.caller_name == "Dashboard" && c.callee_name == "handleSelect"),
        "Expected Dashboard -> handleSelect call inside JSX event handler"
    );

    // Case-insensitive .TSX extension must also select tsx_parser
    let upper_tsx = parser
        .parse_source(Path::new("src/components/Upper.TSX"), tsx_src)
        .expect("parse uppercase TSX");
    assert_eq!(upper_tsx.functions.len(), tsx_mod.functions.len());

    let jsx_mod = parser
        .parse_source(Path::new("src/components/Modal.jsx"), jsx_src)
        .expect("parse jsx");
    let jsx_fn_names: Vec<&str> = jsx_mod.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(jsx_fn_names.contains(&"Modal"), "Missing Modal component: {jsx_fn_names:?}");
    assert!(jsx_fn_names.contains(&"renderHeader"), "Missing renderHeader: {jsx_fn_names:?}");

    let mut graph = ChronosGraph::new();
    graph.ingest_parsed_module_deferred(&jsx_mod);
    graph.resolve_pending_calls_and_routes();
    let modal = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "Modal")
        .expect("Modal node");
    let modal_callees: Vec<&str> = graph
        .callees_of(&modal.id)
        .into_iter()
        .map(|n| n.name.as_str())
        .collect();
    assert!(
        modal_callees.contains(&"renderHeader"),
        "Expected Modal -> renderHeader in JSX graph, got {modal_callees:?}"
    );
}

#[test]
fn commonjs_require_and_exports_extract_and_resolve_across_files() {
    let mut parser = TypeScriptParser::new().expect("TS parser init");

    let foo_js = r#"
function internalHelper(x) {
    return x + 1;
}

module.exports = function defaultFoo(x) {
    return internalHelper(x);
};
"#;

    let bar_js = r#"
exports.alpha = (x) => x * 2;
module.exports.beta = function(y) {
    return y + 3;
};
"#;

    // Homonym trap: identical export names in another module to verify require('./bar') disambiguates
    let other_js = r#"
exports.alpha = () => 999;
module.exports.beta = () => 888;
"#;

    let obj_js = r#"
function implCore() {
    return 10;
}

module.exports = {
    run: () => implCore(),
    aliasCore: implCore,
    compute() {
        return implCore();
    },
};
"#;

    let baz_js = r#"
exports.sideEffectInit = () => {};
"#;

    let anon_js = r#"
module.exports = (x) => x + 42;
"#;

    let main_js = r#"
const defaultFoo = require('./foo.js');
const anon = require('./anon');
const { alpha, beta: renamedBeta } = require('./bar');
const obj = require('./obj');
require('./baz');

function entry() {
    defaultFoo(1);
    anon(1);
    alpha(2);
    renamedBeta(3);
    obj.run();
    obj.aliasCore();
    obj.compute();
}
"#;

    let m_foo = parser.parse_source(Path::new("src/foo.js"), foo_js).unwrap();
    let m_anon = parser.parse_source(Path::new("src/anon.js"), anon_js).unwrap();
    let m_bar = parser.parse_source(Path::new("src/bar.js"), bar_js).unwrap();
    let m_other = parser.parse_source(Path::new("src/other.js"), other_js).unwrap();
    let m_obj = parser.parse_source(Path::new("src/obj.js"), obj_js).unwrap();
    let m_baz = parser.parse_source(Path::new("src/baz.js"), baz_js).unwrap();
    let m_main = parser.parse_source(Path::new("src/main.js"), main_js).unwrap();

    // Verify require() extraction across all 3 forms (default, destructured + alias, bare)
    assert!(
        m_main
            .import_refs
            .iter()
            .any(|i| i.source_module == "./foo.js" && i.imported_names.contains(&"defaultFoo".to_string())),
        "Missing default require('./foo.js'): {:?}",
        m_main.import_refs
    );
    let bar_imp = m_main
        .import_refs
        .iter()
        .find(|i| i.source_module == "./bar")
        .expect("Missing destructured require('./bar')");
    for name in ["alpha", "beta", "renamedBeta"] {
        assert!(
            bar_imp.imported_names.iter().any(|n| n == name),
            "Missing destructured binding '{name}' in {:?}",
            bar_imp.imported_names
        );
    }
    assert!(
        m_main.import_refs.iter().any(|i| i.source_module == "./baz"),
        "Missing bare require('./baz'): {:?}",
        m_main.import_refs
    );

    let mut graph = ChronosGraph::new();
    for m in [&m_foo, &m_anon, &m_bar, &m_other, &m_obj, &m_baz, &m_main] {
        graph.ingest_parsed_module_deferred(m);
    }
    graph.resolve_pending_calls_and_routes();

    let entry = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "entry")
        .expect("entry node");
    let entry_callees: Vec<String> = graph
        .callees_of(&entry.id)
        .into_iter()
        .map(|n| n.id.0.clone())
        .collect();

    assert!(
        entry_callees.iter().any(|id| id == "src/foo.js::Function::defaultFoo"),
        "entry must resolve defaultFoo to src/foo.js::defaultFoo, got {entry_callees:?}"
    );
    assert!(
        entry_callees.iter().any(|id| id == "src/anon.js::Function::anon"),
        "entry must resolve anonymous default export to src/anon.js::anon, got {entry_callees:?}"
    );

    assert!(
        entry_callees.iter().any(|id| id == "src/bar.js::Function::alpha"),
        "entry must resolve alpha to src/bar.js (not other.js), got {entry_callees:?}"
    );
    assert!(
        entry_callees.iter().any(|id| id == "src/bar.js::Function::beta"),
        "entry must resolve aliased renamedBeta to src/bar.js::beta, got {entry_callees:?}"
    );
    assert!(
        !entry_callees.iter().any(|id| id.starts_with("src/other.js")),
        "Homonym module src/other.js must not be falsely linked: {entry_callees:?}"
    );
    for expected in [
        "src/obj.js::Function::run",
        "src/obj.js::Function::aliasCore",
        "src/obj.js::Function::compute",
    ] {
        assert!(
            entry_callees.iter().any(|id| id == expected),
            "Missing CJS object export resolution {expected} in {entry_callees:?}"
        );
    }

    // Default exported function body calls internalHelper
    let default_foo = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "defaultFoo")
        .expect("defaultFoo exported function");
    assert!(
        graph
            .callees_of(&default_foo.id)
            .iter()
            .any(|n| n.name == "internalHelper"),
        "module.exports = function defaultFoo must retain internalHelper call"
    );

    // Alias export wrapper connects aliasCore -> implCore
    let alias_core = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "aliasCore")
        .expect("aliasCore wrapper node");
    assert!(
        graph
            .callees_of(&alias_core.id)
            .iter()
            .any(|n| n.name == "implCore"),
        "aliasCore must call implCore"
    );
}

#[test]
fn fastapi_flask_starlette_routes_preserve_callable_identity_and_exposes_edges() {
    let mut py = PythonParser::new().expect("Py parser");
    let mut ts = TypeScriptParser::new().expect("TS parser");

    let py_src = r#"
def fetch_from_db(item_id: int):
    return {"id": item_id}

@app.get("/items/{item_id}")
async def get_item(item_id: int):
    return fetch_from_db(item_id)

@router.post("/items")
def create_item(name: str):
    return {"name": name}

@app.route("/health", methods=["POST"])
def health_check():
    return "ok"

def batch_load():
    return get_item(1)
"#;

    let ts_src = r#"
export async function loadItemPage(id: number) {
    return fetch(`/items/${id}`);
}
"#;

    let py_mod = py.parse_str(py_src, Path::new("api/routes.py")).unwrap();
    let ts_mod = ts.parse_source(Path::new("web/client.ts"), ts_src).unwrap();

    let mut graph = ChronosGraph::new();
    graph.ingest_parsed_module_deferred(&py_mod);
    graph.ingest_parsed_module_deferred(&ts_mod);
    graph.resolve_pending_calls_and_routes();

    // 1. Callable Function nodes must be preserved for all decorated route handlers
    let get_item_fn = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "get_item")
        .expect("FastAPI async handler get_item must exist as NodeKind::Function");
    assert!(
        graph
            .nodes_by_kind(&NodeKind::Function)
            .iter()
            .any(|n| n.name == "create_item"),
        "FastAPI router handler create_item must exist as NodeKind::Function"
    );
    assert!(
        graph
            .nodes_by_kind(&NodeKind::Function)
            .iter()
            .any(|n| n.name == "health_check"),
        "Flask/Starlette handler health_check must exist as NodeKind::Function"
    );

    // 2. ApiRoute nodes AND EdgeKind::Exposes metadata must still be emitted
    let get_route = graph
        .nodes_by_kind(&NodeKind::ApiRoute)
        .into_iter()
        .find(|n| n.name == "GET /items/{item_id}")
        .expect("ApiRoute GET /items/{item_id} must exist");
    let health_route = graph
        .nodes_by_kind(&NodeKind::ApiRoute)
        .into_iter()
        .find(|n| n.name == "POST /health")
        .expect("ApiRoute POST /health with methods=['POST'] must exist");
    let health_fn = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "health_check")
        .unwrap();

    let all_edges = graph.all_edges();
    assert!(
        all_edges
            .iter()
            .any(|(s, d, e)| s == &get_route.id && d == &get_item_fn.id && e.kind == EdgeKind::Exposes),
        "Expected EdgeKind::Exposes from GET /items/{{item_id}} -> get_item"
    );
    assert!(
        all_edges
            .iter()
            .any(|(s, d, e)| s == &health_route.id && d == &health_fn.id && e.kind == EdgeKind::Exposes),
        "Expected EdgeKind::Exposes from POST /health -> health_check"
    );

    // 3. Direct Python call `batch_load -> get_item` resolves cleanly to the Function node
    let batch_load = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "batch_load")
        .expect("batch_load node");
    assert!(
        graph
            .callees_of(&batch_load.id)
            .iter()
            .any(|c| c.id == get_item_fn.id),
        "Python caller batch_load must resolve to Function::get_item"
    );

    // 4. Calls inside `get_item` originate from `Function::get_item`
    let fetch_db = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "fetch_from_db")
        .expect("fetch_from_db node");
    assert!(
        graph
            .callees_of(&get_item_fn.id)
            .iter()
            .any(|c| c.id == fetch_db.id),
        "get_item must call fetch_from_db"
    );

    // 5. Frontend HTTP call stitches to ApiRoute AND blast radius of fetch_from_db surfaces route
    assert!(
        graph
            .callers_of(&get_route.id)
            .iter()
            .any(|c| c.name == "loadItemPage"),
        "Frontend fetch('/items/${{id}}') must stitch to GET /items/{{item_id}}"
    );
    let impact = ImpactAnalyzer::new(&graph).analyze(&fetch_db.id, true);
    assert!(
        impact
            .affected_routes
            .iter()
            .any(|r| r == "GET /items/{item_id}"),
        "Blast radius of fetch_from_db must surface GET /items/{{item_id}}, got {:?}",
        impact.affected_routes
    );
}

#[test]
fn package_json_and_pyproject_toml_workspace_roots_filter_external_calls() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path();

    // JS/TS monorepo package named "@acme/url" (collides with external root "url")
    let js_pkg_dir = ws.join("packages").join("url-lib");
    let js_src_dir = js_pkg_dir.join("src");
    let js_app_dir = ws.join("packages").join("app").join("src");
    std::fs::create_dir_all(&js_src_dir).unwrap();
    std::fs::create_dir_all(&js_app_dir).unwrap();
    std::fs::write(
        js_pkg_dir.join("package.json"),
        r#"{ "name": "@acme/url", "version": "1.0.0" }"#,
    )
    .unwrap();

    // Python PEP 621 package named "logging" (collides with Python stdlib "logging")
    let py_pkg_dir = ws.join("py-svc");
    let py_src_dir = py_pkg_dir.join("src");
    std::fs::create_dir_all(&py_src_dir).unwrap();
    std::fs::write(
        py_pkg_dir.join("pyproject.toml"),
        "[project]\nname = \"logging\" # workspace package colliding with stdlib\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    // Poetry package named "requests" (collides with external "requests")
    let poetry_dir = ws.join("py-client");
    std::fs::create_dir_all(poetry_dir.join("client")).unwrap();
    std::fs::write(
        poetry_dir.join("pyproject.toml"),
        "[tool.poetry]\nname = \"requests\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let ts_parser_mod = dispatcher
        .parse_source(
            Path::new("packages/url-lib/src/parser.ts"),
            "export function parseTarget(raw: string) { return raw; }\n",
        )
        .unwrap();
    let ts_app_mod = dispatcher
        .parse_source(
            Path::new("packages/app/src/index.ts"),
            r#"
import { parseTarget } from '@acme/url/parser';
export function runJs(raw: string) {
    console.log(JSON.stringify(raw));
    return parseTarget(raw);
}
"#,
        )
        .unwrap();

    let py_emit_mod = dispatcher
        .parse_source(
            Path::new("py-svc/src/emitter.py"),
            "def emit_event(msg: str):\n    return msg\n",
        )
        .unwrap();
    let py_main_mod = dispatcher
        .parse_source(
            Path::new("py-svc/src/main.py"),
            r#"
import json
from logging.emitter import emit_event

def run_py(payload):
    raw = json.dumps(payload)
    return emit_event(raw)
"#,
        )
        .unwrap();

    let py_poetry_mod = dispatcher
        .parse_source(
            Path::new("py-client/client/transport.py"),
            "def send_wire():\n    return True\n",
        )
        .unwrap();
    let py_poetry_caller = dispatcher
        .parse_source(
            Path::new("py-client/client/caller.py"),
            "from requests.client.transport import send_wire\ndef invoke_wire():\n    return send_wire()\n",
        )
        .unwrap();

    let mut graph = ChronosGraph::with_workspace_root(ws.to_path_buf());
    for m in [
        &ts_parser_mod,
        &ts_app_mod,
        &py_emit_mod,
        &py_main_mod,
        &py_poetry_mod,
        &py_poetry_caller,
    ] {
        graph.ingest_parsed_module_deferred(m);
    }
    graph.resolve_pending_calls_and_routes();

    let run_js = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "runJs")
        .unwrap();
    assert!(
        graph
            .callees_of(&run_js.id)
            .iter()
            .any(|c| c.name == "parseTarget"),
        "Scoped package.json import '@acme/url/parser' must resolve via workspace_root"
    );

    let run_py = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "run_py")
        .unwrap();
    assert!(
        graph
            .callees_of(&run_py.id)
            .iter()
            .any(|c| c.name == "emit_event"),
        "pyproject.toml [project] package 'logging' must resolve workspace import 'logging.emitter'"
    );

    let invoke_wire = graph
        .nodes_by_kind(&NodeKind::Function)
        .into_iter()
        .find(|n| n.name == "invoke_wire")
        .unwrap();
    assert!(
        graph
            .callees_of(&invoke_wire.id)
            .iter()
            .any(|c| c.name == "send_wire"),
        "pyproject.toml [tool.poetry] package 'requests' must resolve workspace import"
    );

    // True external calls (console.log, JSON.stringify, json.dumps) must be classified as external
    assert!(
        graph.external_calls >= 3,
        "Expected >= 3 external calls (console.log, JSON.stringify, json.dumps), got {}",
        graph.external_calls
    );
    assert_eq!(
        graph.unresolved_call_sites, 0,
        "Stdlib calls must not leak into unresolved_call_sites"
    );
}

#[test]
fn resolver_no_double_counting_and_deterministic_ordering() {
    let mut dispatcher = LanguageDispatcher::new().unwrap();

    // 1. Non-double-counting across repeated resolve, re-ingest, and incremental eviction
    let src_a_v1 = r#"
use crate::b::target_fn;
pub fn caller_a() {
    let _ = std::mem::size_of::<usize>();
    target_fn();
    target_fn();
    mystery_fn();
}
"#;
    let src_a_v2 = r#"
use crate::b::target_fn;
pub fn caller_a() {
    let _ = std::mem::size_of::<usize>();
    target_fn();
}
"#;
    let src_b = "pub fn target_fn() {}\n";

    let pa1 = dispatcher.parse_source(Path::new("src/a.rs"), src_a_v1).unwrap();
    let pa2 = dispatcher.parse_source(Path::new("src/a.rs"), src_a_v2).unwrap();
    let pb = dispatcher.parse_source(Path::new("src/b.rs"), src_b).unwrap();

    let mut graph = ChronosGraph::new();
    graph.ingest_parsed_module_deferred(&pa1);
    graph.ingest_parsed_module_deferred(&pb);
    graph.resolve_pending_calls_and_routes();

    let baseline = (
        graph.resolved_call_sites,
        graph.external_calls,
        graph.unresolved_call_sites,
    );
    assert_eq!(baseline.0, 2, "Expected 2 distinct call site lines to target_fn");
    assert!(baseline.1 >= 1, "Expected >= 1 external call (std::mem::size_of)");
    assert_eq!(baseline.2, 1, "Expected 1 unresolved call (mystery_fn)");

    // Repeated resolve passes must be strictly idempotent (zero double-counting)
    for _ in 0..3 {
        let added = graph.resolve_pending_calls_and_routes();
        assert_eq!(added, 0);
        assert_eq!(
            (graph.resolved_call_sites, graph.external_calls, graph.unresolved_call_sites),
            baseline,
            "Re-resolving must never double-count call site metrics"
        );
    }

    // Re-ingesting the same module without evicting must NOT double-count
    graph.ingest_parsed_module(&pa1);
    assert_eq!(
        (graph.resolved_call_sites, graph.external_calls, graph.unresolved_call_sites),
        baseline,
        "Re-ingesting unchanged module must not inflate resolved/external/unresolved counts"
    );

    // Evicting + re-ingesting with 1 fewer call and 0 unresolved calls updates counts cleanly
    graph.remove_nodes_for_file(Path::new("src/a.rs"));
    graph.ingest_parsed_module(&pa2);
    assert_eq!(graph.resolved_call_sites, 1, "Expected resolved_call_sites to drop to 1");
    assert_eq!(graph.unresolved_call_sites, 0, "Expected unresolved_call_sites to drop to 0");

    // 2. Deterministic resolution ordering across arbitrary file ingestion permutations (Gate G4)
    let mods = [
        dispatcher
            .parse_source(
                Path::new("src/f1.rs"),
                "pub struct Shared { pub svc: SvcA }\npub struct SvcA;\nimpl SvcA { pub fn ping(&self) {} }\n",
            )
            .unwrap(),
        dispatcher
            .parse_source(
                Path::new("src/f2.rs"),
                "pub struct Shared { pub svc: SvcB }\npub struct SvcB;\nimpl SvcB { pub fn ping(&self) {} }\n",
            )
            .unwrap(),
        dispatcher
            .parse_source(
                Path::new("src/f3.rs"),
                "use crate::f1::SvcA;\npub struct Runner { svc: SvcA }\nimpl Runner {\n    pub fn go(&self) { self.svc.ping(); }\n}\n",
            )
            .unwrap(),
        dispatcher
            .parse_source(
                Path::new("src/f4.rs"),
                "use crate::f3::Runner;\npub fn boot(r: Runner) { r.go(); }\n",
            )
            .unwrap(),
    ];

    let permutations: [[usize; 4]; 4] = [
        [0, 1, 2, 3],
        [3, 2, 1, 0],
        [2, 0, 3, 1],
        [1, 3, 0, 2],
    ];

    let snapshot = |perm: [usize; 4]| {
        let mut g = ChronosGraph::with_workspace_root(PathBuf::from("/repo"));
        for idx in perm {
            g.ingest_parsed_module_deferred(&mods[idx]);
        }
        g.resolve_pending_calls_and_routes();

        let edges: Vec<(String, String, String, Vec<usize>)> = g
            .all_edges()
            .into_iter()
            .map(|(s, d, e)| (s.0, d.0, format!("{:?}", e.kind), e.all_call_site_lines()))
            .collect();
        let mut node_metrics: Vec<(String, u32, u32, bool)> = g
            .all_nodes()
            .into_iter()
            .map(|n| (n.id.0.clone(), n.heuristics.fan_in, n.heuristics.fan_out, n.heuristics.is_recursive))
            .collect();
        node_metrics.sort();
        (
            edges,
            node_metrics,
            g.resolved_call_sites,
            g.external_calls,
            g.unresolved_call_sites,
        )
    };

    let expected = snapshot(permutations[0]);
    for perm in &permutations[1..] {
        assert_eq!(
            snapshot(*perm),
            expected,
            "Resolution order & metrics must be 100% identical across permutation {perm:?}"
        );
    }
}
