use super::*;
use std::path::Path;

const SAMPLE_TS: &str = r#"
import { UserRepository } from './repository';
import { hashPassword } from './utils';

class UserService {
    private repo: UserRepository;

    async getUser(id: string): Promise<User> {
        return this.repo.findById(id);
    }

    async createUser(email: string, password: string): Promise<User> {
        const hashed = await hashPassword(password);
        return this.repo.create({ email, password: hashed });
    }
}

const processOrders = async (orders: Order[]) => {
    for (const order of orders) {
        const user = await getUser(order.userId);
        if (user.isActive) {
            await sendEmail(user.email);
        }
    }
};

export { UserService, processOrders };
"#;

const SAMPLE_EXPRESS: &str = r#"
import express from 'express';
const router = express.Router();

router.get('/users/:id', async (req, res) => {
    const user = await userService.getUser(req.params.id);
    res.json(user);
});

router.post('/users', async (req, res) => {
    const user = await userService.createUser(req.body.email, req.body.password);
    res.status(201).json(user);
});
"#;

const SAMPLE_TEST: &str = r#"
import { UserService } from '../src/services/user';

describe('UserService', () => {
    it('should return a user by id', async () => {
        const service = new UserService();
        const user = await service.getUser('123');
        expect(user).toBeDefined();
    });

    test('should create a new user', async () => {
        const service = new UserService();
        const user = await service.createUser('test@example.com', 'pass');
        expect(user.email).toBe('test@example.com');
    });
});
"#;

#[test]
fn test_parse_class_and_methods() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    let module = parser.parse_source(Path::new("src/services/user.ts"), SAMPLE_TS).expect("Parse failed");
    assert_eq!(module.classes[0].name, "UserService");
    let fn_names: Vec<&str> = module.functions.iter().map(|f| f.name.as_str()).collect();
    assert!(fn_names.contains(&"getUser") && fn_names.contains(&"processOrders"));
    assert!(module.struct_fields.contains(&("UserService".into(), "repo".into(), "UserRepository".into())));
}

#[test]
fn test_parse_express_routes() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    let module = parser.parse_source(Path::new("src/routes/users.ts"), SAMPLE_EXPRESS).expect("Parse failed");
    assert!(!module.api_routes.is_empty());
}

#[test]
fn test_express_route_filter_rejects_non_route_get_and_normalizes_templates() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    let src = r#"
const binaryPath = config.get<string>('mcpBinaryPath');
const cached = cache.get('/key');
router.get('/users/:id', handler);
app.post(`/api/${v}/x`, handleCreate);
app.use('*', fallbackHandler);
"#;
    let module = parser.parse_source(Path::new("src/routes/api.ts"), src).expect("Parse failed");
    let names: Vec<&str> = module.api_routes.iter().map(|r| r.name.as_str()).collect();
    assert!(!names.iter().any(|n| n.contains("mcpBinaryPath")));
    assert!(!names.iter().any(|n| n.contains("/key")));
    assert!(names.contains(&"GET /users/:id"));
    assert!(names.contains(&"POST /api/:param/x"));
    assert!(names.contains(&"USE *"));
}

#[test]
fn test_parse_test_cases() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    let module = parser.parse_source(Path::new("tests/user.test.ts"), SAMPLE_TEST).expect("Parse failed");
    assert!(!module.test_cases.is_empty());
}

#[test]
fn test_parse_imports_namespace_and_aliases() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    let src = r#"
import * as utils from './utils';
import { UserRepository as Repo, hashPassword } from './repository';
"#;
    let module = parser.parse_source(Path::new("src/services/user.ts"), src).expect("Parse failed");
    let utils_imp = module.import_refs.iter().find(|i| i.source_module == "./utils").unwrap();
    assert!(utils_imp.imported_names.contains(&"*".to_string()));
    assert!(utils_imp.imported_names.contains(&"utils".to_string()));
    let repo_imp = module.import_refs.iter().find(|i| i.source_module == "./repository").unwrap();
    assert!(repo_imp.imported_names.contains(&"UserRepository".to_string()));
    assert!(repo_imp.imported_names.contains(&"Repo".to_string()));
    assert!(repo_imp.imported_names.contains(&"hashPassword".to_string()));
}

#[test]
fn test_ts_multi_class_caller_ids_and_multiline_chain_lines() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    let src = r#"
class Alpha {
    run(svc: OrderService) {
        for (const x of items) {
            svc
                .validate(x)
                .commit();
        }
    }
}
class Beta {
    run() {
        helper();
    }
}
"#;
    let module = parser.parse_source(Path::new("src/multi.ts"), src).expect("Parse failed");
    let validate = module.call_refs.iter().find(|c| c.callee_name == "validate").unwrap();
    let commit = module.call_refs.iter().find(|c| c.callee_name == "commit").unwrap();
    let helper = module.call_refs.iter().find(|c| c.callee_name == "helper").unwrap();

    assert_eq!(validate.caller_name, "Alpha::run");
    assert_eq!(helper.caller_name, "Beta::run");
    assert_ne!(validate.caller_id, helper.caller_id);
    assert_eq!(validate.call_site_line, 6);
    assert_eq!(commit.call_site_line, 7);
    assert_eq!(validate.qualifier.as_deref(), Some("svc"));
    assert_eq!(validate.call_kind, CallKind::Method);
    assert_eq!(validate.enclosing_loop_depth, 1);
    assert!(module
        .local_types
        .iter()
        .any(|(id, var, ty)| Some(id) == validate.caller_id.as_ref() && var == "svc" && ty == "OrderService"));
}

#[test]
fn test_heuristics_computation() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    let complex_fn = r#"
async function complexFunction(a: string, b: number, c: boolean): Promise<void> {
    if (a.length > 0) {
        for (let i = 0; i < b; i++) {
            if (c && a.includes('x')) {
                try { await doSomething(a, i); } catch (e) { console.error(e); }
            } else if (!c || b > 100) {
                await doOther(a);
            }
        }
    }
}
"#;
    let module = parser.parse_source(Path::new("src/complex.ts"), complex_fn).expect("Parse failed");
    let fn_node = &module.functions[0];
    assert!(fn_node.heuristics.cyclomatic_complexity > 3);
    assert!(fn_node.heuristics.param_count >= 3);
}

#[test]
fn test_sloc_counting() {
    let source = "// comment\n\nconst x = 1;\n// another comment\nconst y = 2;";
    assert_eq!(count_sloc(source), 2);
}

#[test]
fn test_nonexistent_file_returns_error() {
    let mut parser = TypeScriptParser::new().expect("Parser init failed");
    assert!(parser.parse_file(Path::new("/nonexistent/file.ts")).is_err());
}
