import json
import tempfile
import unittest
from pathlib import Path

import xboard_route_contract as contract


class RouteParserTests(unittest.TestCase):
    def parse(self, source: str, prefix: str = "/api/v1"):
        cleaned = contract.strip_php_comments(source)
        return contract.parse_route_calls(
            cleaned,
            "fixture.php",
            contract.GroupContext(prefix=prefix),
            contract.parse_imports(cleaned),
        )

    def test_comments_are_ignored_but_strings_survive(self):
        routes = self.parse(
            """
            <?php
            // $router->get('/commented', [Nope::class, 'nope']);
            /* $router->post('/also-commented', [Nope::class, 'nope']); */
            $router->get('/literal//path', [FooController::class, 'show']); # ignored
            """
        )
        self.assertEqual([(r.path, r.method, r.handler) for r in routes], [("/api/v1/literal//path", "GET", "show")])

    def test_any_is_explicit_any_not_done_or_all_methods(self):
        routes = self.parse("$router->any('/fetch', [AdminController::class, 'fetch']);")
        self.assertEqual(len(routes), 1)
        self.assertEqual(routes[0].method, "ANY")

    def test_method_names_are_case_insensitive(self):
        routes = self.parse("$router->Post('/save', [AdminController::class, 'save']);")
        self.assertEqual(routes[0].method, "POST")

    def test_nested_prefix_and_middleware_are_inherited(self):
        routes = self.parse(
            """
            $router->group(['prefix' => 'admin', 'middleware' => ['admin', 'log']], function ($router) {
                $router->group(['prefix' => 'plan'], function ($router) {
                    $router->get('/fetch', [PlanController::class, 'fetch']);
                });
            });
            """
        )
        self.assertEqual(len(routes), 1)
        self.assertEqual(routes[0].path, "/api/v1/admin/plan/fetch")
        self.assertEqual(routes[0].middleware, ("admin", "log"))
        self.assertEqual(routes[0].group, "api/v1/admin/plan")

    def test_match_expands_only_declared_methods(self):
        routes = self.parse("$router->match(['GET', 'post'], '/notify', [PayController::class, 'notify']);")
        self.assertEqual([route.method for route in routes], ["GET", "POST"])

    def test_secure_path_and_subscribe_path_are_symbolic(self):
        routes = self.parse(
            """
            Route::get('/' . admin_setting('secure_path', 'fallback'), function () {});
            Route::get('/' . admin_setting('subscribe_path', 's') . '/{token}', [ClientController::class, 'subscribe']);
            """,
            prefix="",
        )
        self.assertEqual([route.path for route in routes], ["/{secure_path}", "/{subscribe_path}/{token}"])

    def test_registration_mapping_does_not_mark_unregistered_as_registered(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "native.rs"
            path.write_text(
                """
                // .route(\"/api/v1/no\", get(nope))
                Router::new().route(\"/api/v1/yes\", get(real_handler));
                """,
                encoding="utf-8",
            )
            registrations = contract.parse_rust_registrations(path)
        routes = self.parse(
            "$router->get('/yes', [FooController::class, 'show']);\n$router->get('/no', [FooController::class, 'no']);"
        )
        mapped = contract.apply_registration(routes, registrations)
        self.assertEqual({route.path: route.registration for route in mapped}, {"/api/v1/yes": "REGISTERED", "/api/v1/no": "UNREGISTERED"})


class ContractDeterminismTests(unittest.TestCase):
    def test_source_tree_hash_and_output_are_deterministic(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "app/Http/Routes/V1").mkdir(parents=True)
            (root / "app/Http/Routes/V2").mkdir(parents=True)
            (root / "routes").mkdir()
            source = "<?php\n$router->get('/x', [Foo::class, 'x']);\n"
            (root / "app/Http/Routes/V1/A.php").write_text(source, encoding="utf-8")
            (root / "routes/web.php").write_text("<?php\nRoute::get('/', function () {});\n", encoding="utf-8")
            first = contract.build_contract(root, root)
            second = contract.build_contract(root, root)
        self.assertEqual(first, second)
        self.assertEqual(first["summary"]["actual_route_count"], 2)
        self.assertEqual(json.dumps(first, ensure_ascii=False, sort_keys=True), json.dumps(second, ensure_ascii=False, sort_keys=True))


def php_route(path: str, method: str = "GET") -> contract.Route:
    return contract.Route(path, method, "NoticeController", "fetch", "api/v2/{secure_path}/notice", ("api",), "fixture.php", 1)


class RustRegistrationParserTests(unittest.TestCase):
    def registrations(self, source: str):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "native.rs"
            path.write_text(source, encoding="utf-8")
            return contract.parse_rust_registrations(path)

    def test_nested_router_routes_take_the_mount_and_are_not_global(self):
        regs = self.registrations(
            """
            let admin_api = Router::new()
                .route("/notice/fetch", get(notice_fetch))
                .route("/ticket/fetch", get(ticket_fetch).post(ticket_fetch_post));
            let app = Router::new()
                .nest(&format!("/api/v2/{admin_path}"), admin_api)
                .route("/", get(root));
            """
        )
        paths = {(r.path, r.methods) for r in regs}
        self.assertIn(("/api/v2/{admin_path}/notice/fetch", ("GET",)), paths)
        self.assertIn(("/api/v2/{admin_path}/ticket/fetch", ("GET",)), paths)
        self.assertIn(("/api/v2/{admin_path}/ticket/fetch", ("POST",)), paths)
        self.assertIn(("/", ("GET",)), paths)
        # The relative paths must never be read as global registrations.
        self.assertFalse(any(r.path == "/notice/fetch" for r in regs))

    def test_nested_route_maps_to_secure_path_contract(self):
        regs = self.registrations(
            """
            let admin_api = Router::new().route("/notice/fetch", get(xboard_admin_notice_fetch));
            let app = Router::new().nest(&format!("/api/v2/{admin_path}"), admin_api);
            """
        )
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/notice/fetch")], regs)
        self.assertEqual(mapped[0].registration, "REGISTERED")
        self.assertEqual(mapped[0].registration_handler, "xboard_admin_notice_fetch")

    def test_wrong_mount_does_not_register_the_contract_path(self):
        regs = self.registrations(
            """
            let admin_api = Router::new().route("/notice/fetch", get(xboard_admin_notice_fetch));
            let app = Router::new().nest("/api/v1/not-the-admin-path", admin_api);
            """
        )
        self.assertEqual([r.path for r in regs], ["/api/v1/not-the-admin-path/notice/fetch"])
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/notice/fetch")], regs)
        self.assertEqual(mapped[0].registration, "UNREGISTERED")

    def test_unmatched_nest_variable_is_ignored(self):
        regs = self.registrations(
            """
            let app = Router::new().nest(&format!("/api/v2/{admin_path}"), undefined_router);
            """
        )
        self.assertEqual(regs, [])
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/notice/fetch")], regs)
        self.assertEqual(mapped[0].registration, "UNREGISTERED")

    def test_unresolvable_mount_drops_routes_instead_of_globalising_them(self):
        regs = self.registrations(
            """
            let admin_api = Router::new().route("/notice/fetch", get(xboard_admin_notice_fetch));
            let app = Router::new().nest(admin_mount_from_runtime(), admin_api);
            """
        )
        self.assertEqual(regs, [])

    def test_handler_name_alone_does_not_register_a_path(self):
        regs = self.registrations(
            """
            let app = Router::new().route("/api/v1/other", get(shared_handler));
            """
        )
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/notice/fetch")], regs)
        self.assertEqual(mapped[0].registration, "UNREGISTERED")

    def test_get_and_post_satisfy_an_any_route(self):
        regs = self.registrations(
            """
            let admin_api = Router::new().route("/ticket/fetch", get(ticket_fetch).post(ticket_fetch_post));
            let app = Router::new().nest(&format!("/api/v2/{admin_path}"), admin_api);
            """
        )
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/ticket/fetch", "ANY")], regs)
        self.assertEqual(mapped[0].registration, "REGISTERED")
        # GET+POST UI compatibility, reported as the union, not a hidden single verb.
        self.assertEqual(mapped[0].registration_methods, ("GET", "POST"))
        self.assertEqual(mapped[0].registration_handler, "ticket_fetch, ticket_fetch_post")

    def test_get_only_does_not_satisfy_an_any_route(self):
        regs = self.registrations(
            """
            let admin_api = Router::new().route("/notice/fetch", get(notice_fetch));
            let app = Router::new().nest(&format!("/api/v2/{admin_path}"), admin_api);
            """
        )
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/notice/fetch", "ANY")], regs)
        self.assertEqual(mapped[0].registration, "UNREGISTERED")
        self.assertEqual(mapped[0].registration_methods, ())
        self.assertIsNone(mapped[0].registration_handler)

    def test_post_only_does_not_satisfy_an_any_route(self):
        regs = self.registrations(
            """
            let admin_api = Router::new().route("/ticket/fetch", post(ticket_fetch_post));
            let app = Router::new().nest(&format!("/api/v2/{admin_path}"), admin_api);
            """
        )
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/ticket/fetch", "ANY")], regs)
        self.assertEqual(mapped[0].registration, "UNREGISTERED")

    def test_explicit_any_registration_satisfies_an_any_route(self):
        regs = [contract.Registration("/api/v2/{admin_path}/notice/fetch", ("ANY",), "explicit_any", "fixture.rs", 1)]
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/notice/fetch", "ANY")], regs)
        self.assertEqual(mapped[0].registration, "REGISTERED")
        self.assertEqual(mapped[0].registration_methods, ("ANY",))

    def test_any_route_does_not_match_an_unrelated_path_shape(self):
        regs = self.registrations(
            """
            let admin_api = Router::new().route("/notice/fetch", get(notice_fetch).post(notice_fetch_post));
            let app = Router::new().nest(&format!("/api/v2/{admin_path}"), admin_api);
            """
        )
        mapped = contract.apply_registration([php_route("/api/v2/{secure_path}/other/fetch", "ANY")], regs)
        self.assertEqual(mapped[0].registration, "UNREGISTERED")


if __name__ == "__main__":
    unittest.main()
