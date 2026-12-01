#!/usr/bin/env python3
"""Generate a deterministic, source-based XBoard route contract.

This module deliberately uses only the Python standard library.  It parses the
checked-in PHP route declarations as source text; it does not boot Laravel or
connect to a server.  The parser is intentionally conservative: anything that
cannot be proved from the selected source tree is reported as UNVERIFIED.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable, Iterator, Sequence

DEFAULT_PROJECT_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_SOURCE_ROOT = Path("../xboard-reference-r35")
DEFAULT_OUTPUT_JSON = Path(__file__).resolve().parent / "xboard_route_contract.json"
DEFAULT_OUTPUT_MARKDOWN = DEFAULT_PROJECT_ROOT / "docs/XBOARD_ROUTE_TABLE.md"
DEFAULT_CURRENT_REGISTRATION_SOURCE = DEFAULT_PROJECT_ROOT / "src/native_app.rs"
LEGACY_REFERENCE = DEFAULT_PROJECT_ROOT / "src/legacy_xboard_main.rs"

ROUTE_DIRS = ("app/Http/Routes/V1", "app/Http/Routes/V2")
WEB_ROUTE = "routes/web.php"


@dataclass(frozen=True)
class Route:
    path: str
    method: str
    controller: str
    handler: str
    group: str
    middleware: tuple[str, ...]
    source: str
    line: int
    registration: str = "UNREGISTERED"
    registration_handler: str | None = None
    registration_methods: tuple[str, ...] = ()
    legacy_reference: str = "UNVERIFIED"

    def as_dict(self) -> dict[str, object]:
        return {
            "path": self.path,
            "method": self.method,
            "controller": self.controller,
            "handler": self.handler,
            "group": self.group,
            "middleware": list(self.middleware),
            "source": self.source,
            "line": self.line,
            "registration": self.registration,
            "registration_handler": self.registration_handler,
            "registration_methods": list(self.registration_methods),
            "legacy_reference": self.legacy_reference,
        }


@dataclass
class GroupContext:
    prefix: str = ""
    middleware: tuple[str, ...] = ()
    name: str = ""
    line_offset: int = 0


@dataclass
class Registration:
    path: str
    methods: tuple[str, ...]
    handler: str
    source: str
    line: int

    def as_dict(self) -> dict[str, object]:
        return {
            "path": self.path,
            "methods": list(self.methods),
            "handler": self.handler,
            "source": self.source,
            "line": self.line,
        }


def strip_php_comments(text: str) -> str:
    """Remove //, # and /* */ comments without touching quoted strings."""
    out: list[str] = []
    i = 0
    state = "code"
    quote = ""
    while i < len(text):
        c = text[i]
        n = text[i + 1] if i + 1 < len(text) else ""
        if state == "code":
            if c in ("'", '"'):
                state, quote = "string", c
                out.append(c)
                i += 1
            elif c == "/" and n == "/":
                state = "line"
                out.extend("  ")
                i += 2
            elif c == "#":
                state = "line"
                out.append(" ")
                i += 1
            elif c == "/" and n == "*":
                state = "block"
                out.extend("  ")
                i += 2
            else:
                out.append(c)
                i += 1
        elif state == "string":
            out.append(c)
            if c == "\\" and i + 1 < len(text):
                out.append(text[i + 1])
                i += 2
            elif c == quote:
                state, quote = "code", ""
                i += 1
            else:
                i += 1
        elif state == "line":
            if c == "\n":
                state = "code"
                out.append("\n")
            else:
                out.append(" ")
            i += 1
        else:
            if c == "*" and n == "/":
                state = "code"
                out.extend("  ")
                i += 2
            else:
                out.append("\n" if c == "\n" else " ")
                i += 1
    return "".join(out)


def split_top_level(text: str, delimiter: str = ",") -> list[str]:
    """Split a PHP argument list while respecting strings and brackets."""
    parts: list[str] = []
    start = 0
    stack: list[str] = []
    quote = ""
    i = 0
    pairs = {"(": ")", "[": "]", "{": "}"}
    while i < len(text):
        c = text[i]
        if quote:
            if c == "\\":
                i += 2
                continue
            if c == quote:
                quote = ""
            i += 1
            continue
        if c in ("'", '"'):
            quote = c
        elif c in pairs:
            stack.append(pairs[c])
        elif stack and c == stack[-1]:
            stack.pop()
        elif not stack and text.startswith(delimiter, i):
            parts.append(text[start:i].strip())
            i += len(delimiter)
            start = i
            continue
        i += 1
    parts.append(text[start:].strip())
    return parts


def find_balanced(text: str, start: int, opening: str = "(") -> tuple[str, int]:
    closing = {"(": ")", "[": "]", "{": "}"}[opening]
    if start >= len(text) or text[start] != opening:
        raise ValueError(f"expected {opening} at {start}")
    depth = 0
    quote = ""
    i = start
    body_start = start + 1
    while i < len(text):
        c = text[i]
        if quote:
            if c == "\\":
                i += 2
                continue
            if c == quote:
                quote = ""
            i += 1
            continue
        if c in ("'", '"'):
            quote = c
        elif c == opening:
            depth += 1
        elif c == closing:
            depth -= 1
            if depth == 0:
                return text[body_start:i], i + 1
        i += 1
    raise ValueError("unbalanced expression")


def php_string(expr: str) -> str | None:
    expr = expr.strip()
    if len(expr) < 2 or expr[0] not in ("'", '"') or expr[-1] != expr[0]:
        return None
    quote = expr[0]
    escaped = False
    for index, char in enumerate(expr[1:-1], 1):
        if escaped:
            escaped = False
        elif char == "\\":
            escaped = True
        elif char == quote:
            return None
    value = expr[1:-1]
    return bytes(value, "utf-8").decode("unicode_escape") if "\\" in value else value


def php_scalar(expr: str) -> str | None:
    value = php_string(expr)
    if value is not None:
        return value
    # A route path assembled from a literal and a known secure-path expression
    # is kept symbolic rather than guessed from app.key.
    compact = re.sub(r"\s+", "", expr)
    if "subscribe_path" in compact:
        return "{subscribe_path}/{token}"
    if "secure_path" in compact:
        return "{secure_path}"
    return None


def normalize_path(*parts: str) -> str:
    values = [p.strip().strip("/") for p in parts if p and p.strip().strip("/")]
    return "/" + "/".join(values) if values else "/"


def clean_controller(value: str, imports: dict[str, str]) -> str:
    value = value.strip()
    if re.match(r"^(?:static\s+)?function\b", value, re.I):
        return "Closure@inline"
    if value.startswith("[") and value.endswith("]"): 
        items = split_top_level(value[1:-1])
        if len(items) >= 2:
            controller = items[0].strip()
            handler = php_string(items[1]) or items[1].strip().strip("'")
            return f"{resolve_class(controller, imports)}@{handler}"
    quoted = php_string(value)
    if quoted is not None:
        return quoted.replace("\\\\", "\\")
    return value


def resolve_class(value: str, imports: dict[str, str]) -> str:
    value = value.strip().lstrip("\\")
    if value.endswith("::class"):
        value = value[:-7].strip()
    if "\\" not in value and value in imports:
        return imports[value].lstrip("\\")
    return value


def parse_imports(text: str) -> dict[str, str]:
    result: dict[str, str] = {}
    for match in re.finditer(r"^\s*use\s+([^;]+);", text, re.M):
        clause = match.group(1).strip()
        if clause.startswith("function ") or clause.startswith("const "):
            continue
        bits = re.split(r"\s+as\s+", clause, maxsplit=1, flags=re.I)
        full = bits[0].strip().lstrip("\\")
        short = bits[1].strip() if len(bits) == 2 else full.rsplit("\\", 1)[-1]
        result[short] = full
    return result


def parse_group_options(expr: str) -> tuple[str, tuple[str, ...]]:
    prefix = ""
    middleware: list[str] = []
    # Only literal array options are proven; dynamic expressions remain absent.
    for match in re.finditer(r"(['\"])(prefix|middleware)\1\s*=>\s*(\[[^\]]*\]|['\"][^'\"]*['\"])", expr, re.S):
        name, raw = match.group(2), match.group(3).strip()
        if raw.startswith("["):
            values = [php_string(item) for item in split_top_level(raw[1:-1])]
            values = [item for item in values if item is not None]
        else:
            scalar = php_string(raw)
            values = [scalar] if scalar is not None else []
        if name == "prefix" and values:
            prefix = values[0]
        elif name == "middleware":
            middleware.extend(values)
    return prefix, tuple(middleware)


def route_group_name(path: str) -> str:
    return path.strip("/") or "web"


def iter_method_calls(text: str, method_names: Sequence[str]) -> Iterator[tuple[str, str, int]]:
    pattern = re.compile(r"\$[A-Za-z_][A-Za-z0-9_]*\s*->\s*(" + "|".join(method_names) + r")\s*\(", re.I)
    for match in pattern.finditer(text):
        opening = text.find("(", match.start())
        try:
            args, end = find_balanced(text, opening)
        except ValueError:
            continue
        line = text.count("\n", 0, match.start()) + 1
        yield match.group(1), args, line


def parse_route_calls(text: str, source: str, base_context: GroupContext, imports: dict[str, str]) -> list[Route]:
    """Parse calls in a route source, including nested groups by recursion."""
    routes: list[Route] = []
    # Recursive group parser walks lexical call order.  A group callback body is
    # the only brace-delimited argument and is parsed under inherited context.
    group_re = re.compile(r"\$[A-Za-z_][A-Za-z0-9_]*\s*->\s*group\s*\(", re.I)
    route_re = re.compile(r"(?:\$[A-Za-z_][A-Za-z0-9_]*\s*->|Route\s*::)\s*(get|post|put|patch|delete|options|head|any|match)\s*\(", re.I)
    events: list[tuple[int, str, re.Match[str]]] = []
    for m in group_re.finditer(text):
        events.append((m.start(), "group", m))
    for m in route_re.finditer(text):
        events.append((m.start(), "route", m))
    events.sort(key=lambda item: item[0])
    consumed_until = -1
    for position, kind, match in events:
        if position < consumed_until:
            continue
        opening = text.find("(", match.start())
        try:
            args, end = find_balanced(text, opening)
        except ValueError:
            continue
        if kind == "group":
            parts = split_top_level(args)
            if not parts:
                continue
            options = parts[0]
            prefix, middleware = parse_group_options(options)
            callback_body = ""
            brace = re.search(r"\{", args)
            if brace:
                try:
                    callback_body, _ = find_balanced(args, brace.start(), "{")
                except ValueError:
                    callback_body = ""
            if not prefix and "secure_path" in options.replace(" ", ""):
                prefix = "{secure_path}"
            child = GroupContext(
                prefix=normalize_path(base_context.prefix, prefix),
                middleware=base_context.middleware + middleware,
                name=normalize_path(base_context.prefix, prefix).strip("/"),
                line_offset=base_context.line_offset + text.count("\n", 0, opening + 2 + brace.start()) if brace else base_context.line_offset,
            )
            routes.extend(parse_route_calls(callback_body, source, child, imports))
            consumed_until = end
            continue
        method = match.group(1).lower()
        parts = split_top_level(args)
        if method == "match":
            # In Laravel match([...], path, action), unlike other calls.
            if len(parts) < 3:
                continue
            methods = tuple((php_string(item) or item.strip()).upper() for item in split_top_level(parts[0][1:-1])) if parts[0].startswith("[") else ()
            path_value = php_scalar(parts[1])
            action_expr = parts[2]
            if path_value is None:
                continue
            if not methods:
                methods = ("UNVERIFIED",)
        else:
            if len(parts) < 2:
                continue
            path_value = php_scalar(parts[0])
            action_expr = parts[-1]
            if path_value is None:
                continue
            methods = ("ANY",) if method == "any" else (method.upper(),)
        path = normalize_path(base_context.prefix, path_value)
        controller_handler = clean_controller(action_expr, imports)
        if "@" in controller_handler:
            controller, handler = controller_handler.rsplit("@", 1)
        else:
            controller, handler = controller_handler, "UNVERIFIED"
        middleware = base_context.middleware
        chain = text[end:text.find(";", end) if ";" in text[end:] else end]
        for extra in re.finditer(r"->\s*middleware\s*\(\s*(['\"])([^'\"]+)\1\s*\)", chain):
            middleware += (extra.group(2),)
        for actual_method in methods:
            routes.append(Route(path, actual_method, controller, handler, route_group_name(base_context.name), middleware, source, base_context.line_offset + text.count("\n", 0, match.start()) + 1))
        consumed_until = end
    return routes


def parse_php_routes(source_root: Path) -> list[Route]:
    routes: list[Route] = []
    for relative_dir in ROUTE_DIRS:
        directory = source_root / Path(relative_dir)
        if not directory.is_dir():
            continue
        for path in sorted(directory.glob("*.php")):
            original = path.read_text(encoding="utf-8")
            text = strip_php_comments(original)
            imports = parse_imports(text)
            version = relative_dir.rsplit("/", 1)[-1]
            routes.extend(parse_route_calls(text, relative_dir + "/" + path.name, GroupContext(prefix="/api/" + version.lower(), middleware=("api",)), imports))
    web_path = source_root / WEB_ROUTE
    if web_path.is_file():
        original = web_path.read_text(encoding="utf-8")
        text = strip_php_comments(original)
        imports = parse_imports(text)
        routes.extend(parse_route_calls(text, WEB_ROUTE, GroupContext(middleware=("web",), name="web"), imports))
    return sorted(routes, key=lambda route: (route.path, route.method, route.source, route.line, route.controller, route.handler))


@dataclass
class RustRouterChain:
    """One `Router::new()` expression chain.

    `var` is the `let`-bound name when the chain is assigned, `routes` holds the
    relative paths of its `.route()` calls, and `nests` records `.nest(mount, var)`
    mounts so a nested router's relative paths can be given their mount prefix.
    """

    var: str | None
    routes: list[tuple[str, tuple[tuple[str, str], ...], int]]
    nests: list[tuple[str, str]]


ROUTER_NEW_RE = re.compile(r"Router\s*::\s*new\s*\(\s*\)")
RUST_ROUTE_METHOD_RE = re.compile(r"\b(get|post|put|patch|delete|options|head)\s*\(\s*([A-Za-z_][A-Za-z0-9_]*)", re.I)
RUST_ROUTE_PATH_RE = re.compile(r"\s*\"([^\"]+)\"\s*")
RUST_IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def rust_format_path(template: str) -> str:
    """Turn a Rust `format!` template into a route path.

    A named placeholder (`{admin_path}`) stays symbolic so the route-shape
    comparison can treat it like the PHP `{secure_path}`; unnamed or expression
    placeholders collapse to `{dynamic}`. No value is ever guessed.
    """
    out: list[str] = []
    i = 0
    while i < len(template):
        c = template[i]
        if c == "{":
            if i + 1 < len(template) and template[i + 1] == "{":
                out.append("{")
                i += 2
                continue
            end = template.find("}", i + 1)
            if end == -1:
                out.append(c)
                i += 1
                continue
            name = re.split(r"[:.]", template[i + 1 : end])[0].strip()
            out.append("{" + name + "}" if RUST_IDENT_RE.fullmatch(name) else "{dynamic}")
            i = end + 1
        elif c == "}" and i + 1 < len(template) and template[i + 1] == "}":
            out.append("}")
            i += 2
        else:
            out.append(c)
            i += 1
    return "".join(out)


def resolve_rust_mount(expr: str) -> str | None:
    """Resolve a `.nest()` mount expression to a path, or None when it is not a
    literal or `format!("...")` that can be proved from source."""
    body = expr.strip()
    if body.startswith("&"):
        body = body[1:].strip()
    format_call = re.match(r"format!\s*\(", body)
    if format_call:
        opening = body.find("(", format_call.start())
        try:
            args, _ = find_balanced(body, opening)
        except ValueError:
            return None
        parts = split_top_level(args)
        template = php_string(parts[0]) if parts else None
        return rust_format_path(template) if template is not None else None
    return php_string(body)


def parse_rust_router_chains(text: str) -> list[RustRouterChain]:
    """Collect every `Router::new()` chain with only the method calls chained to
    it. A `.route()` inside a nested router is attributed to that router's own
    variable, so a relative path is never read as a global route."""
    chains: list[RustRouterChain] = []
    for match in ROUTER_NEW_RE.finditer(text):
        var_match = re.search(r"let\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*$", text[: match.start()])
        routes: list[tuple[str, tuple[tuple[str, str], ...], int]] = []
        nests: list[tuple[str, str]] = []
        index = match.end()
        while True:
            cursor = index
            while cursor < len(text) and text[cursor].isspace():
                cursor += 1
            if cursor >= len(text) or text[cursor] != ".":
                break
            method_match = re.match(r"\.\s*([A-Za-z_][A-Za-z0-9_]*)\s*\(", text[cursor:])
            if not method_match:
                break
            opening = cursor + method_match.end() - 1
            try:
                args, end = find_balanced(text, opening)
            except ValueError:
                break
            name = method_match.group(1)
            line = text.count("\n", 0, cursor) + 1
            if name == "route":
                parts = split_top_level(args)
                path_match = re.fullmatch(r"\s*\"([^\"]+)\"\s*", parts[0]) if parts else None
                if len(parts) >= 2 and path_match:
                    handlers = tuple((method.upper(), handler) for method, handler in RUST_ROUTE_METHOD_RE.findall(",".join(parts[1:])))
                    if not handlers:
                        handlers = (("UNVERIFIED", ", ".join(parts[1:]).strip()),)
                    routes.append((path_match.group(1), handlers, line))
            elif name == "nest":
                parts = split_top_level(args)
                if len(parts) >= 2:
                    target = parts[1].strip()
                    if RUST_IDENT_RE.fullmatch(target):
                        nests.append((parts[0], target))
            index = end
        chains.append(RustRouterChain(var_match.group(1) if var_match else None, routes, nests))
    return chains


def parse_rust_registrations(path: Path) -> list[Registration]:
    if not path.is_file():
        return []
    text = strip_rust_comments(path.read_text(encoding="utf-8"))
    chains = parse_rust_router_chains(text)
    known = {chain.var for chain in chains if chain.var}
    # A nested router's relative paths take the mount as prefix. When the mount
    # cannot be resolved the routes are dropped entirely: a relative path such as
    # `/notice/fetch` must never be mistaken for a global registration.
    mounts: dict[str, str | None] = {}
    for chain in chains:
        for mount_expr, target in chain.nests:
            if target in known:
                mounts[target] = resolve_rust_mount(mount_expr)
    registrations: list[Registration] = []
    for chain in chains:
        if chain.var is not None and chain.var in mounts:
            prefix = mounts[chain.var]
            if prefix is None:
                continue
        else:
            prefix = ""
        for relative, handlers, line in chain.routes:
            route_path = normalize_path(prefix, relative)
            for method, handler in handlers:
                registrations.append(Registration(route_path, (method,), handler, path.as_posix(), line))
    return sorted(registrations, key=lambda item: (item.path, item.methods, item.handler, item.line))


def strip_rust_comments(text: str) -> str:
    # Rust comments in the registration block have the same lexical forms as
    # PHP except for #; reusing the scanner avoids matching commented routes.
    return strip_php_comments(text)


def route_match_key(path: str) -> str:
    # Compare PHP {id} and Rust {id} by shape, but retain the source route path.
    return re.sub(r"\{[^}]+\}", "{}", path.rstrip("/")) or "/"


def apply_registration(routes: list[Route], registrations: list[Registration]) -> list[Route]:
    by_key: dict[tuple[str, str], list[Registration]] = {}
    by_path: dict[str, list[Registration]] = {}
    for registration in registrations:
        key = route_match_key(registration.path)
        by_path.setdefault(key, []).append(registration)
        for method in registration.methods:
            by_key.setdefault((key, method), []).append(registration)
    updated: list[Route] = []
    for route in routes:
        key = route_match_key(route.path)
        if route.method == "ANY":
            candidates: list[Registration] = list(by_path.get(key, []))
            # An upstream `any()` route accepts every HTTP verb. This contract only
            # claims evidence of GET+POST UI compatibility: a path shape counts as
            # registered when its registrations together cover GET and POST (or an
            # explicit Rust ANY). A single-verb path shape stays UNREGISTERED. This
            # is not a claim that every verb is implemented.
            covered = {method for candidate in candidates for method in candidate.methods}
            if "ANY" not in covered and not {"GET", "POST"} <= covered:
                candidates = []
        else:
            candidates = list(by_key.get((key, route.method), []))
            candidates.extend(by_key.get((key, "ANY"), []))
        if candidates:
            registration = "REGISTERED"
            methods = tuple(sorted({method for candidate in candidates for method in candidate.methods}))
            handler = ", ".join(sorted({candidate.handler for candidate in candidates}))
        else:
            registration = "UNREGISTERED"
            handler = None
            methods = ()
        updated.append(Route(**{**route.__dict__, "registration": registration, "registration_handler": handler, "registration_methods": methods}))
    return updated


def source_tree_sha(root: Path, relative_files: Iterable[str]) -> str:
    digest = hashlib.sha256()
    for relative in sorted(relative_files):
        path = root / relative
        digest.update(relative.replace("\\", "/").encode())
        digest.update(b"\0")
        digest.update(path.read_bytes())
        digest.update(b"\0")
    return digest.hexdigest()


def file_sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else "UNVERIFIED"


def inventory(source_root: Path) -> dict[str, object]:
    kernel = source_root / "app/Console/Kernel.php"
    kernel_text = strip_php_comments(kernel.read_text(encoding="utf-8")) if kernel.is_file() else ""
    tasks = sorted(set(re.findall(r"\$schedule->command\(\s*['\"]([^'\"]+)", kernel_text)))
    command_files = sorted(str(p.relative_to(source_root)).replace("\\", "/") for p in (source_root / "app/Console/Commands").glob("*.php")) if (source_root / "app/Console/Commands").is_dir() else []
    payment_plugins = []
    core = source_root / "plugins-core"
    for config in sorted(core.glob("*/config.json")) if core.is_dir() else []:
        try:
            data = json.loads(config.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        if data.get("type") == "payment":
            payment_plugins.append({"code": data.get("code", config.parent.name), "source": str(config.relative_to(source_root)).replace("\\", "/")})
    plugin_route_files = sorted(str(p.relative_to(source_root)).replace("\\", "/") for base in (source_root / "plugins", source_root / "plugins-core") if base.is_dir() for p in base.glob("*/routes/*.php"))
    theme_files = sorted(str(p.relative_to(source_root)).replace("\\", "/") for base in (source_root / "theme", source_root / "storage/theme", source_root / "public/theme") if base.is_dir() for p in base.rglob("*") if p.is_file())
    return {
        "console_tasks": {
            "status": "VERIFIED" if kernel.is_file() else "UNVERIFIED",
            "scheduled_commands": tasks,
            "command_files": command_files,
            "plugin_schedule_status": "UNVERIFIED",
            "source": "app/Console/Kernel.php",
        },
        "payment_drivers": {
            "status": "UNVERIFIED",
            "mechanism_status": "VERIFIED",
            "resolution": "PaymentService -> enabled payment plugins -> HookManager available_payment_methods",
            "plugins_core_payment_configs": payment_plugins,
            "enabled_runtime_drivers": "UNVERIFIED (database/plugin enablement is runtime state)",
            "source": ["app/Services/PaymentService.php", "app/Services/Plugin/PluginManager.php", "app/Contracts/PaymentInterface.php"],
        },
        "plugin_dynamic_routes": {
            "status": "UNVERIFIED",
            "mechanism_status": "VERIFIED",
            "mechanism": "enabled plugins load plugins/{Code}/routes/web.php and routes/api.php at runtime",
            "route_files_present": plugin_route_files,
            "enabled_runtime_routes": "UNVERIFIED (enabled plugin rows and user plugin tree are runtime/input state)",
            "source": "app/Services/Plugin/PluginManager.php",
        },
        "theme_assets": {
            "status": "VERIFIED",
            "runtime_selection_status": "UNVERIFIED",
            "mechanism": "ThemeService resolves theme/ then storage/theme/, and copies selected theme to public/theme/",
            "files_observed": theme_files,
            "source": ["app/Services/ThemeService.php", "routes/web.php"],
        },
    }


def legacy_status(route: Route, legacy_text: str) -> str:
    if not legacy_text:
        return "UNVERIFIED"
    # Legacy source is a shape reference only; do not infer DONE from a name.
    return "PRESENT" if route.path in legacy_text else "UNVERIFIED"


def build_contract(source_root: Path = DEFAULT_SOURCE_ROOT, project_root: Path = DEFAULT_PROJECT_ROOT) -> dict[str, object]:
    route_files = [str(Path(directory) / file.name).replace("\\", "/") for directory in ROUTE_DIRS for file in sorted((source_root / directory).glob("*.php"))]
    if (source_root / WEB_ROUTE).is_file():
        route_files.append(WEB_ROUTE)
    routes = parse_php_routes(source_root)
    registrations = parse_rust_registrations(project_root / "src/native_app.rs")
    routes = apply_registration(routes, registrations)
    legacy_text = (project_root / "src/legacy_xboard_main.rs").read_text(encoding="utf-8") if (project_root / "src/legacy_xboard_main.rs").is_file() else ""
    routes = [Route(**{**route.__dict__, "legacy_reference": legacy_status(route, legacy_text)}) for route in routes]
    source_commit = "UNVERIFIED"
    git_dir = source_root / ".git"
    if git_dir.exists():
        import subprocess
        try:
            source_commit = subprocess.run(["git", "-C", str(source_root), "rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
        except (OSError, subprocess.CalledProcessError):
            source_commit = "UNVERIFIED"
    source_sha = source_tree_sha(source_root, route_files)
    return {
        "contract": "WP-CONTRACT-1",
        "generator": "tools/contracts/xboard_route_contract.py",
        "source": {"root": str(source_root), "commit": source_commit, "route_source_tree_sha256": source_sha, "route_files": route_files},
        "current_registration_source": {"path": "src/native_app.rs", "sha256": file_sha(project_root / "src/native_app.rs"), "registration_count": len(registrations), "registrations": [item.as_dict() for item in registrations]},
        "legacy_reference": {"path": "src/legacy_xboard_main.rs", "status": "REFERENCE_ONLY", "sha256": file_sha(project_root / "src/legacy_xboard_main.rs")},
        "summary": {
            "actual_route_count": len(routes),
            "route_declaration_count": len({(route.source, route.line, route.path, route.controller, route.handler) for route in routes}),
            "api_route_declaration_count": len({(route.source, route.line, route.path, route.controller, route.handler) for route in routes if route.source.startswith("app/Http/Routes/")}),
            "web_route_declaration_count": len({(route.source, route.line, route.path, route.controller, route.handler) for route in routes if route.source == WEB_ROUTE}),
            "registered_route_count": sum(1 for route in routes if route.registration == "REGISTERED"),
            "unregistered_route_count": sum(1 for route in routes if route.registration != "REGISTERED"),
            "methods": {method: sum(1 for route in routes if route.method == method) for method in sorted({route.method for route in routes})},
            "baseline_221_match": len({(route.source, route.line, route.path, route.controller, route.handler) for route in routes if route.source.startswith("app/Http/Routes/")}) == 221,
        },
        "inventory": inventory(source_root),
        "routes": [route.as_dict() for route in routes],
    }


def markdown(contract: dict[str, object]) -> str:
    source = contract["source"]
    summary = contract["summary"]
    lines = [
        "# XBoard Route Contract",
        "",
        "> Generated by `tools/contracts/xboard_route_contract.py`; source parsing only, no server connection.",
        "",
        f"- Contract: `{contract['contract']}`",
        f"- Source commit: `{source['commit']}`",
        f"- Route-source SHA-256: `{source['route_source_tree_sha256']}`",
        f"- Expanded method rows: **{summary['actual_route_count']}**",
        f"- Route declarations: **{summary['route_declaration_count']}** total (**{summary['api_route_declaration_count']} API + {summary['web_route_declaration_count']} web)",
        f"- Current registration count: **{summary['registered_route_count']}** (registration is evidence only, not DONE)",
        f"- Unregistered route count: **{summary['unregistered_route_count']}**",
        f"- Baseline 221 match: **{'YES' if summary['baseline_221_match'] else 'NO'}**",
        "",
        "## Evidence and scope",
        "",
        "- Routes are parsed from `app/Http/Routes/V1/*.php`, `app/Http/Routes/V2/*.php`, and `routes/web.php`.",
        "- Comments are removed lexically before parsing; dynamic `secure_path` is represented as `{secure_path}`.",
        "- `src/native_app.rs` is read-only evidence for current registration mapping. `REGISTERED` does not mean implementation parity or DONE.",
        "- `src/legacy_xboard_main.rs` is reference-only shape evidence.",
        "",
        "## Route table",
        "",
        "| # | Method | Path | Controller | Handler | Group | Middleware | Current registration | Legacy reference | Source |",
        "|---:|---|---|---|---|---|---|---|---|---|",
    ]
    for index, route in enumerate(contract["routes"], 1):
        middleware = ", ".join(route["middleware"]) or "-"
        source = f"`{route['source']}:{route['line']}`"
        reg = route["registration"]
        if route.get("registration_handler"):
            reg += f" ({route['registration_handler']})"
        lines.append("| {} | {} | `{}` | `{}` | `{}` | `{}` | {} | {} | {} | {} |".format(index, route["method"], route["path"], route["controller"], route["handler"], route["group"] or "-", middleware, reg, route["legacy_reference"], source))
    inv = contract["inventory"]
    lines.extend(["", "## Supplementary inventory", "", "### Console tasks", "", f"Status: **{inv['console_tasks']['status']}**", "", "- Scheduled commands: " + (", ".join(f"`{x}`" for x in inv["console_tasks"]["scheduled_commands"]) or "none") + ".", "- Command files: " + (", ".join(f"`{x}`" for x in inv["console_tasks"]["command_files"]) or "UNVERIFIED") + ".", "", "### Payment drivers", "", f"Status: **{inv['payment_drivers']['status']}**; mechanism: **{inv['payment_drivers']['mechanism_status']}**; {inv['payment_drivers']['resolution']}; enabled runtime drivers: {inv['payment_drivers']['enabled_runtime_drivers']}.", "", "- Core payment configs: " + (", ".join(f"`{x['code']}` ({x['source']})" for x in inv["payment_drivers"]["plugins_core_payment_configs"]) or "none observed") + ".", "", "### Plugins and dynamic routes", "", f"Status: **{inv['plugin_dynamic_routes']['status']}**; mechanism: **{inv['plugin_dynamic_routes']['mechanism_status']}**; {inv['plugin_dynamic_routes']['mechanism']}; enabled runtime routes: {inv['plugin_dynamic_routes']['enabled_runtime_routes']}.", "", "- Route files present in the reference tree: " + (", ".join(f"`{x}`" for x in inv["plugin_dynamic_routes"]["route_files_present"]) or "none observed; enabled/database-provided routes remain UNVERIFIED") + ".", "", "### Theme assets", "", f"Status: **{inv['theme_assets']['status']}**; runtime selection: **{inv['theme_assets']['runtime_selection_status']}**; {inv['theme_assets']['mechanism']}.", "", "- Observed asset files: " + (", ".join(f"`{x}`" for x in inv["theme_assets"]["files_observed"]) or "none observed") + ".", "", "## Regeneration", "", "```text", "python tools/contracts/xboard_route_contract.py --write", "python tools/contracts/xboard_route_contract.py --check", "```", ""])
    return "\n".join(lines)


def write_outputs(contract: dict[str, object], output_json: Path, output_markdown: Path) -> None:
    output_json.parent.mkdir(parents=True, exist_ok=True)
    output_markdown.parent.mkdir(parents=True, exist_ok=True)
    output_json.write_text(json.dumps(contract, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    output_markdown.write_text(markdown(contract), encoding="utf-8")


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-root", type=Path, default=DEFAULT_SOURCE_ROOT)
    parser.add_argument("--project-root", type=Path, default=DEFAULT_PROJECT_ROOT)
    parser.add_argument("--output-json", type=Path, default=DEFAULT_OUTPUT_JSON)
    parser.add_argument("--output-markdown", type=Path, default=DEFAULT_OUTPUT_MARKDOWN)
    parser.add_argument("--write", action="store_true", help="write JSON and Markdown outputs")
    parser.add_argument("--check", action="store_true", help="verify generated outputs match current source")
    args = parser.parse_args(argv)
    contract = build_contract(args.source_root, args.project_root)
    expected_json = json.dumps(contract, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    expected_markdown = markdown(contract)
    if args.check:
        actual_json = args.output_json.read_text(encoding="utf-8") if args.output_json.is_file() else ""
        actual_markdown = args.output_markdown.read_text(encoding="utf-8") if args.output_markdown.is_file() else ""
        if actual_json != expected_json or actual_markdown != expected_markdown:
            print("generated outputs are stale", file=sys.stderr)
            return 1
        print(f"OK {contract['summary']['actual_route_count']} method rows / {contract['summary']['api_route_declaration_count']} API declarations; outputs are reproducible")
        return 0
    if args.write:
        write_outputs(contract, args.output_json, args.output_markdown)
        print(f"wrote {contract['summary']['actual_route_count']} method rows / {contract['summary']['api_route_declaration_count']} API declarations to {args.output_json} and {args.output_markdown}")
        return 0
    print(json.dumps(contract, ensure_ascii=False, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
