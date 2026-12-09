#!/usr/bin/env python3
"""
parse_bindings.py - Walk openDAQ C binding headers and emit a JSONL stream
of parsed bindings (functions, interfaces, enums, typedefs, error codes).

Two sources in the openDAQ repository are read:

  bindings/c/include/   the generated C headers: function signatures, typedefs,
                        enums and error codes.
  core/**/include/      the C++ interface headers the C headers are generated
                        from: interface inheritance, list/dict element types,
                        default argument values and doc comments.  The C
                        headers do not carry these, so they are matched to the
                        C functions by name (IDevice::getDevices is
                        daqDevice_getDevices).

Usage:
    python parse_bindings.py --opendaq-repo tmp/openDAQ/
    python parse_bindings.py --opendaq-repo tmp/openDAQ/ --kinds function interface

Each line of stdout is a JSON object with a "kind" discriminator.  Example:

  {"kind": "function",
   "name": "daqDevice_addDevices",
   "return_type": {"name": "daqErrCode"},
   "arguments": [
     {"name": "self",           "type": {"name": "daqDevice"}},
     {"name": "devices",        "type": {"name": "daqDict", "pointer_depth": 2, "key_type": "String", "value_type": "Device"}},
     {"name": "connectionArgs", "type": {"name": "daqDict", "pointer_depth": 1, "key_type": "String", "value_type": "PropertyObject"}}
   ],
   "docstring": "@brief Connects to multiple devices in parallel ...\\n...",
   "source_file": "bindings/c/include/copendaq/device/device.h"}

JSON schema (per kind):

  function:
    name           : str     — full C function name (e.g. "daqDevice_addDevices")
                               class / method split on the first '_'
    return_type    : TypeDesc
    arguments[]    : { name: str, type: TypeDesc, default_value: str? }
                               default_value present only for arguments with
                               a default in the C++ declaration
    docstring      : str     - doxygen text from the C++ declaration, line
                               breaks kept
    source_file    : str     - relative path from the repo root

  interface:
    name           : str     - e.g. "daqDevice"
    parent         : str     - parent interface from DECLARE_OPENDAQ_INTERFACE
    docstring      : str
    source_file    : str     - the C header declaring daqDevice_getInterfaceId

  typedef:
    name           : str     - C typedef name
    category       : "opaque" | "struct" | "enum" | "callback" | "alias"
    pointer_depth  : int     - present only when > 0
    base_type      : str     - (alias only) underlying type name
    enum_entries[] : { name: str, value: int|null }
    struct_fields[]: { name: str, type: TypeDesc }

  error_code:
    name           : str     - symbolic name, normalized to the OPENDAQ_ spelling
                               (e.g. "OPENDAQ_ERR_NOTFOUND", "OPENDAQ_SUCCESS")
    code           : int     - full 32-bit status code (0x80000000 | type<<16 | code)
    source_file    : str     - relative path from the repo root

  TypeDesc  (inline object, never appears as a top-level record):
    name           : str     - base type (e.g. "daqDict", "uint32_t", "void")
    pointer_depth  : int?    - (>0 only) number of '*' levels (e.g. daqDict** has pointer_depth=2)
    key_type       : str?    - (Dict only) key type name
    value_type     : str?    - (List/Dict only) element/value type name
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable


# ---------------------------------------------------------------------------
# Patterns (compiled once)
# ---------------------------------------------------------------------------

# C++: DECLARE_OPENDAQ_INTERFACE(IDevice, IFolder)
CPP_INTERFACE_RE = re.compile(
    r"\bDECLARE_OPENDAQ_INTERFACE(?:_EX)?\s*\(\s*I(\w+)\s*,\s*I(\w+)\s*\)"
)

# C++: virtual ErrCode INTERFACE_FUNC getDevices(IList** devices, ISearchFilter* searchFilter = nullptr) = 0;
CPP_METHOD_RE = re.compile(
    r"\bvirtual\s+(?:ErrCode|void)\s+INTERFACE_FUNC\w*\s+(\w+)\s*\((.*?)\)\s*(?:const\s*)?=\s*0\s*;",
    re.S,
)

# C++: OPENDAQ_DECLARE_CLASS_FACTORY[_WITH_INTERFACE...](LIBRARY_FACTORY, Name, [IInterface,] args...)
CPP_FACTORY_RE = re.compile(r"\bOPENDAQ_DECLARE_CLASS_FACTORY(\w*)\s*\(")

# C++: a `// [...]` annotation line, e.g.
#   // [elementType(signals, ISignal), returnSelf]
#   // [templateType(event, "PropertyObjectPtr, PropertyValueEventArgsPtr"), returnSelf]
CPP_ANNOTATION_LINE_RE = re.compile(r"^[ \t]*//[ \t]*\[(.*)\][ \t]*$", re.M)
CPP_TYPE_ANNOTATION_RE = re.compile(r"(templateType|elementType)\s*\(([^()]*)\)")

# Doxygen /** ... @brief ... */ block (greedy across lines)
DOXY_BLOCK_RE = re.compile(r"/\*!.*?\*/", re.S)

# /* ... */ comment, doxygen or not
BLOCK_COMMENT_RE = re.compile(r"/\*.*?\*/", re.S)
# // ... comment
SL_COMMENT_RE = re.compile(r"//[^\n]*")

# Preprocessor directives
PREPROCESSOR_RE = re.compile(r"^\s*#.*$", re.M)

# Numeric #define for enum value resolution
DEFINE_RE = re.compile(
    r"^\s*#define\s+(?P<name>[A-Za-z_]\w*)\s+(?P<value>\(?[-+]?0[xX][0-9A-Fa-f]+|\(?[-+]?\d+\)?)\s*$",
    re.M,
)

# Error-code macros.  A status code is built by the DAQ_ERROR_CODE(type, code)
# macro as 0x80000000 | (type << 16) | code; the headers spell the macros with
# either a DAQ_ or OPENDAQ_ prefix interchangeably, and key the type by the
# suffix after ERRTYPE_ (e.g. GENERIC, OPENDAQ, COREOBJECTS).
ERRTYPE_DEFINE_RE = re.compile(r"#define\s+(?:OPENDAQ|DAQ)_ERRTYPE_(\w+)\s+0x([0-9A-Fa-f]+)u?")
ERROR_CODE_RE = re.compile(
    r"#define\s+(?:OPENDAQ|DAQ)_ERR_(\w+)\s+"
    r"(?:OPENDAQ|DAQ)_ERROR_CODE\(\s*(?:OPENDAQ|DAQ)_ERRTYPE_(\w+)\s*,\s*0x([0-9A-Fa-f]+)u?\s*\)"
)
SUCCESS_DEFINE_RE = re.compile(r"#define\s+(?:OPENDAQ|DAQ)_SUCCESS\s+0x([0-9A-Fa-f]+)u?")

# Opaque struct typedef: typedef struct daqFoo daqFoo;
OPAQUE_STRUCT_RE = re.compile(r"typedef\s+struct\s+(\w+)\s+(\w+)\s*;", re.S)

# Concrete struct typedef: typedef struct daqFoo { ... } daqFoo;
CONCRETE_STRUCT_RE = re.compile(
    r"typedef\s+struct\s+(\w+)\s*\{(?P<body>.*?)\}\s*(\w+)\s*;", re.S
)

# Enum typedef: typedef enum daqFoo { ... } daqFoo;
ENUM_RE = re.compile(
    r"typedef\s+enum\s+(\w+)\s*\{(?P<body>.*?)\}\s*(\w+)\s*;", re.S
)

# Function pointer typedef: typedef RetType (*daqCallback)(args);
FUNCTION_POINTER_RE = re.compile(
    r"typedef\s+(?P<ret>[^;()]+?)\(\s*\*\s*(\w+)\s*\)\s*\((?P<args>.*?)\)\s*;", re.S
)

# Simple typedef: typedef BaseType NewName;
SIMPLE_TYPEDEF_RE = re.compile(
    r"typedef\s+(?!struct\b)(?!enum\b)(.*?)\s+(\w+)\s*;"
)

# Function declaration: return_type EXPORTED daqName_method(args);
FUNCTION_RE = re.compile(
    r"([A-Za-z_][A-Za-z0-9_\s\*]*?)\s+EXPORTED\s+"
    r"(\w+)\s*\(([^;]*)\)\s*;",
    re.S,
)

# Argument split: type_and_name
ARG_SPLIT_RE = re.compile(r"^(?P<type>.+?)(?P<name>[A-Za-z_]\w*)$")

IGNORED_FILENAMES = {"copendaq_private.h"}


# ---------------------------------------------------------------------------
# Dataclasses for JSON output
# ---------------------------------------------------------------------------

@dataclass
class TypeDesc:
    """Describes a C type in the parsed output."""
    name: str          # base type name e.g. "daqDict", "uint32_t", "int"
    pointer_depth: int = 0  # number of * levels
    is_const: bool = False
    key_type: str | None = None     # for Dict: key type
    value_type: str | None = None   # for List: element type; for Dict: value type


@dataclass
class ArgumentDesc:
    """Describes one function argument."""
    name: str
    type: TypeDesc
    default_value: str | None = None    # source-language default, from a // [defaultValue(...)] annotation


@dataclass
class FunctionDesc:
    """Describes a parsed C function declaration."""
    kind: str = "function"
    name: str = ""                    # full C name e.g. daqDevice_getInfo
    return_type: TypeDesc | None = None
    arguments: list[ArgumentDesc] | None = None
    docstring: str = ""               # raw docstring (brief + params + details)
    source_file: str = ""             # relative path from repo root


@dataclass
class InterfaceDesc:
    """Describes a DECLARE_OPENDAQ_INTERFACE declaration."""
    kind: str = "interface"
    name: str = ""                    # e.g. daqDevice
    parent: str = ""                  # e.g. daqFolder
    docstring: str = ""
    source_file: str = ""


@dataclass
class ErrorCodeDesc:
    """Describes one openDAQ status code and its symbolic name."""
    kind: str = "error_code"
    name: str = ""                    # normalized to the OPENDAQ_ spelling, e.g. OPENDAQ_ERR_NOTFOUND
    code: int = 0                     # full 32-bit status code (0x80000000 | type<<16 | code)
    source_file: str = ""


@dataclass
class TypedefDesc:
    """Describes a typedef (opaque struct, enum, function pointer, alias)."""
    kind: str = "typedef"
    name: str = ""                    # e.g. daqDevice
    category: str = ""                # "opaque", "enum", "callback", "alias", "struct"
    base_type: str | None = None      # for aliases
    pointer_depth: int = 0            # for pointer aliases
    enum_entries: list[dict] | None = None  # [{name: "daqCtBool", value: 0}, ...]
    struct_fields: list[dict] | None = None
    docstring: str = ""
    source_file: str = ""


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

def normalize_type(type_spec: str) -> tuple[str, int, bool]:
    """Split a C type string into base name, pointer depth, const flag."""
    normalized = " ".join(type_spec.replace("*", " * ").split())
    tokens = normalized.split()
    is_const = "const" in tokens
    tokens = [t for t in tokens if t not in {"const", "volatile", "restrict"}]
    pointer_depth = tokens.count("*")
    base_tokens = [t for t in tokens if t != "*"]
    base = " ".join(base_tokens) if base_tokens else "void"
    return base, pointer_depth, is_const


def make_type_desc(type_spec: str) -> TypeDesc:
    """Create a TypeDesc from a raw C type specifier."""
    base, pd, is_const = normalize_type(type_spec)
    return TypeDesc(name=base, pointer_depth=pd, is_const=is_const)


def split_arg_decl(declaration: str) -> tuple[str, str]:
    """Split 'type name' into (type, name)."""
    declaration = " ".join(declaration.split())
    m = ARG_SPLIT_RE.match(declaration)
    if not m:
        raise ValueError(f"Cannot split argument declaration: {declaration}")
    return m.group("type").strip(), m.group("name")


def parse_enum_entries(body: str, defines: dict[str, int] | None = None) -> list[dict]:
    """Parse comma-separated enum entries, optionally with = value.
    Uses *defines* to resolve #define'd constant values."""
    if defines is None:
        defines = {}
    entries: list[dict] = []
    current_value: int | None = -1
    for raw_entry in body.split(","):
        entry = raw_entry.strip()
        if not entry:
            continue
        if "=" in entry:
            name, value_text = [part.strip() for part in entry.split("=", 1)]
            try:
                current_value = int(value_text, 0)
            except ValueError:
                # Try resolving via #define
                if value_text in defines:
                    current_value = defines[value_text]
                else:
                    current_value = None
        else:
            name = entry.strip()
            if current_value is not None:
                current_value += 1
        entries.append({"name": name, "value": current_value})
    return entries


def parse_struct_fields(body: str) -> list[dict]:
    """Parse semicolon-separated struct fields into name/type entries."""
    fields: list[dict] = []
    for raw_field in body.split(";"):
        field = raw_field.strip()
        if not field:
            continue
        try:
            type_part, name = split_arg_decl(field)
            td = make_type_desc(type_part)
            ftype: dict = {"name": td.name}
            if td.pointer_depth:
                ftype["pointer_depth"] = td.pointer_depth
            fields.append({"name": name, "type": ftype})
        except ValueError:
            continue
    return fields


def scan_numeric_defines(raw_text: str) -> dict[str, int]:
    """Collect #define'd integer constants for enum value resolution."""
    defines: dict[str, int] = {}
    for m in DEFINE_RE.finditer(raw_text):
        value_text = m.group("value").strip()
        if value_text.startswith("(") and value_text.endswith(")"):
            value_text = value_text[1:-1].strip()
        try:
            defines[m.group("name")] = int(value_text, 0)
        except ValueError:
            continue
    return defines


def extract_docstring_summary(doxy_text: str) -> str:
    """The text of a /*! ... */ doxygen block, without the comment delimiters,
    the leading * of each line, and doxygen group markers (@{ / @}).  Line
    breaks and blank lines stay: the generator's doc renderer reads them."""
    lines: list[str] = []
    for line in doxy_text[3:-2].split("\n"):
        stripped = line.strip()
        if stripped.startswith("*"):
            stripped = stripped[1:].strip()
        if stripped not in ("@{", "@}"):
            lines.append(stripped)
    return "\n".join(lines).strip()


# ---------------------------------------------------------------------------
# C++ interface metadata
# ---------------------------------------------------------------------------

@dataclass
class ArgumentMeta:
    key_type: str | None = None
    value_type: str | None = None
    default_value: str | None = None


@dataclass
class FunctionMeta:
    docstring: str = ""
    arguments: dict[str, ArgumentMeta] = field(default_factory=dict)


@dataclass
class InterfaceMeta:
    parent: str = ""
    docstring: str = ""


def _strip_interface_prefix(type_name: str) -> str:
    """ISignal -> Signal; names that are not interfaces stay as they are."""
    type_name = type_name.strip()
    if len(type_name) > 1 and type_name[0] == "I" and type_name[1].isupper():
        return type_name[1:]
    return type_name


def _blank_non_newlines(text: str) -> str:
    return re.sub(r"[^\n]", " ", text)


def _blank_matches(text: str, pattern: re.Pattern) -> str:
    return pattern.sub(lambda m: _blank_non_newlines(m.group(0)), text)


def _code_only(text: str) -> str:
    """*text* with comments and preprocessor lines blanked out, keeping every
    other character at its offset.  Block comments go first, so a `//` inside
    one (a URL, say) cannot hide its closing `*/`."""
    for pattern in (BLOCK_COMMENT_RE, SL_COMMENT_RE, PREPROCESSOR_RE):
        text = _blank_matches(text, pattern)
    return text


def _matching_close(text: str, open_index: int, opening: str, closing: str) -> int:
    depth = 0
    for i in range(open_index, len(text)):
        if text[i] == opening:
            depth += 1
        elif text[i] == closing:
            depth -= 1
            if depth == 0:
                return i
    raise ValueError(f"unbalanced {opening!r} at offset {open_index}")


def _split_top_level(text: str) -> list[str]:
    """Split on commas that are not nested in parentheses, brackets or braces."""
    parts: list[str] = []
    depth = 0
    current: list[str] = []
    for ch in text:
        if ch in "(<{":
            depth += 1
        elif ch in ")>}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append("".join(current))
            current = []
        else:
            current.append(ch)
    parts.append("".join(current))
    return [p.strip() for p in parts if p.strip()]


def _cpp_doc_before(
    offset: int, gap_start: int, doxy_blocks: list[tuple[int, int, str]], code_only: str
) -> str:
    """The doxygen block nearest before *offset* that starts after *gap_start*
    (the end of the previous declaration) and has only comments between its
    end and *offset*."""
    best: tuple[int, int, str] | None = None
    for start, end, raw in doxy_blocks:
        if gap_start <= start and end <= offset:
            best = (start, end, raw)
    if best is None or code_only[best[1]:offset].strip():
        return ""
    return extract_docstring_summary(best[2])


def _cpp_type_annotations(text: str, start: int, end: int) -> dict[str, ArgumentMeta]:
    """templateType / elementType annotations on `// [...]` lines in a range.

    Two or more types name a dictionary's key and value types (RTGen reads
    elementType(dictionary, IString, IBaseObject) that way too); one type names
    a list's element type."""
    found: dict[str, ArgumentMeta] = {}
    for line in CPP_ANNOTATION_LINE_RE.finditer(text, start, end):
        for item in CPP_TYPE_ANNOTATION_RE.finditer(line.group(1)):
            parts = [_strip_interface_prefix(p) for p in item.group(2).replace('"', "").split(",")]
            param, types = parts[0], [t for t in parts[1:] if t]
            if len(types) >= 2:
                found[param] = ArgumentMeta(key_type=types[0], value_type=types[-1])
            elif types:
                found[param] = ArgumentMeta(value_type=types[0])
    return found


def _cpp_arguments(raw_args: str) -> list[tuple[str, str | None]]:
    """(name, default) per argument of a C++ method declaration."""
    arguments: list[tuple[str, str | None]] = []
    for part in _split_top_level(raw_args):
        default = None
        if "=" in part:
            part, default = (p.strip() for p in part.split("=", 1))
        try:
            arguments.append((split_arg_decl(part)[1], default))
        except ValueError:
            pass
    return arguments


class CppMetadata:
    """Interface and function metadata from the C++ headers, keyed by C name."""

    def __init__(self) -> None:
        self.interfaces: dict[str, InterfaceMeta] = {}
        self.functions: dict[str, FunctionMeta] = {}

    @classmethod
    def load(cls, repo_root: Path) -> "CppMetadata":
        metadata = cls()
        core = repo_root / "core"
        if not core.is_dir():
            raise ValueError(f"No core/ directory with the C++ interface headers under {repo_root}")
        for path in sorted(core.rglob("*.h")):
            parts = path.relative_to(repo_root).parts
            if "include" not in parts or "tests" in parts:
                continue
            metadata._parse_header(path.read_text(encoding="utf-8", errors="replace"))
        return metadata

    def _parse_header(self, text: str) -> None:
        doxy_blocks = [(m.start(), m.end(), m.group(0)) for m in DOXY_BLOCK_RE.finditer(text)]
        code_only = _code_only(text)

        declarations = [(m, self._parse_interface) for m in CPP_INTERFACE_RE.finditer(code_only)]
        declarations += [(m, self._parse_factory) for m in CPP_FACTORY_RE.finditer(code_only)]
        declarations.sort(key=lambda d: d[0].start())

        gap_start = 0
        for m, parse in declarations:
            gap_start = parse(text, code_only, doxy_blocks, gap_start, m)

    def _parse_interface(self, text, code_only, doxy_blocks, gap_start, m) -> int:
        name, parent = m.group(1), m.group(2)
        self.interfaces["daq" + name] = InterfaceMeta(
            parent="daq" + parent,
            docstring=_cpp_doc_before(m.start(), gap_start, doxy_blocks, code_only),
        )
        body_open = code_only.index("{", m.end())
        body_close = _matching_close(code_only, body_open, "{", "}")
        method_gap = body_open + 1
        for method in CPP_METHOD_RE.finditer(code_only, body_open, body_close):
            annotations = _cpp_type_annotations(text, method_gap, method.start())
            arguments: dict[str, ArgumentMeta] = {}
            for arg_name, default in _cpp_arguments(method.group(2)):
                meta = annotations.get(arg_name, ArgumentMeta())
                meta.default_value = default
                arguments[arg_name] = meta
            self.functions[f"daq{name}_{method.group(1)}"] = FunctionMeta(
                docstring=_cpp_doc_before(method.start(), method_gap, doxy_blocks, code_only),
                arguments=arguments,
            )
            method_gap = method.end()
        return body_close + 1

    def _parse_factory(self, text, code_only, doxy_blocks, gap_start, m) -> int:
        open_paren = m.end() - 1
        close_paren = _matching_close(code_only, open_paren, "(", ")")
        variant = m.group(1)
        # Templated factories have no C counterpart.
        if not variant.startswith("_WITH_INTERFACE_TEMPLATE"):
            macro_args = _split_top_level(code_only[open_paren + 1:close_paren])
            factory_name = macro_args[1]
            interface = factory_name if variant == "" else _strip_interface_prefix(macro_args[2])
            self.functions[f"daq{interface}_create{factory_name}"] = FunctionMeta(
                docstring=_cpp_doc_before(m.start(), gap_start, doxy_blocks, code_only),
            )
        return close_paren + 1


# ---------------------------------------------------------------------------
# C header parser
# ---------------------------------------------------------------------------

class HeaderParser:
    """Parses a single C header file and extracts bindings."""

    def __init__(self, source_file: str, metadata: CppMetadata):
        self.source_file = source_file
        self.metadata = metadata
        self.interfaces: list[InterfaceDesc] = []
        self.functions: list[FunctionDesc] = []
        self.typedefs: list[TypedefDesc] = []
        self.error_codes: list[ErrorCodeDesc] = []

    def parse(self, raw_text: str) -> None:
        """Parse raw header text and populate self.{interfaces, functions, typedefs}."""

        # --- Phase 1: function declarations ---
        # Matched with comments and preprocessor lines blanked out, so a
        # commented-out declaration is not picked up.
        code_only = _code_only(raw_text)
        func_matches: list[tuple[str, str, str]] = []  # (return_str, name, args_str)
        for m in FUNCTION_RE.finditer(code_only):
            func_matches.append((m.group(1).strip(), m.group(2), m.group(3).strip()))

        # --- Phase 2: the same comment-free view for structural parsing ---
        text_no_comments = code_only

        # Resolve #define constants for enum values
        defines = scan_numeric_defines(raw_text)

        # --- Phase 3: parse structural typedefs & collect category info ---
        type_categories: dict[str, str] = {}  # name -> "opaque" | "struct" | "enum" | "callback" | "alias"

        for m in OPAQUE_STRUCT_RE.finditer(text_no_comments):
            c_name = m.group(2)
            type_categories[c_name] = "opaque"
            self.typedefs.append(TypedefDesc(
                kind="typedef", name=c_name, category="opaque",
                pointer_depth=1, source_file=self.source_file,
            ))

        for m in CONCRETE_STRUCT_RE.finditer(text_no_comments):
            c_name = m.group(3)
            type_categories[c_name] = "struct"
            self.typedefs.append(TypedefDesc(
                kind="typedef", name=c_name, category="struct",
                struct_fields=parse_struct_fields(m.group("body")),
                source_file=self.source_file,
            ))

        for m in ENUM_RE.finditer(text_no_comments):
            c_name = m.group(3)
            type_categories[c_name] = "enum"
            self.typedefs.append(TypedefDesc(
                kind="typedef", name=c_name, category="enum",
                enum_entries=parse_enum_entries(m.group("body"), defines),
                source_file=self.source_file,
            ))

        for m in FUNCTION_POINTER_RE.finditer(text_no_comments):
            c_name = m.group(2)
            type_categories[c_name] = "callback"
            self.typedefs.append(TypedefDesc(
                kind="typedef", name=c_name, category="callback",
                pointer_depth=1, source_file=self.source_file,
            ))

        consumed_spans = (
            [m.span() for m in OPAQUE_STRUCT_RE.finditer(text_no_comments)]
            + [m.span() for m in CONCRETE_STRUCT_RE.finditer(text_no_comments)]
            + [m.span() for m in ENUM_RE.finditer(text_no_comments)]
            + [m.span() for m in FUNCTION_POINTER_RE.finditer(text_no_comments)]
        )
        mutable = list(text_no_comments)
        for start, end in consumed_spans:
            for i in range(start, end):
                mutable[i] = " "
        text_simple = "".join(mutable)
        for m in SIMPLE_TYPEDEF_RE.finditer(text_simple):
            base, pd, _ = normalize_type(m.group(1))
            alias_name = m.group(2)
            # Resolve category: if base is a known daq type, inherit; else it's a plain alias
            cat = type_categories.get(base, "alias")
            type_categories[alias_name] = cat
            self.typedefs.append(TypedefDesc(
                kind="typedef", name=alias_name, category=cat,
                base_type=base, pointer_depth=pd, source_file=self.source_file,
            ))

        # --- Phase 4: interfaces ---
        # A header binds an interface when it declares daqX_getInterfaceId;
        # inheritance and docs come from the C++ declaration of IX.
        for _, func_name, _ in func_matches:
            if not func_name.endswith("_getInterfaceId"):
                continue
            name = func_name[: -len("_getInterfaceId")]
            meta = self.metadata.interfaces.get(name)
            if meta is not None:
                self.interfaces.append(InterfaceDesc(
                    name=name, parent=meta.parent, docstring=meta.docstring,
                    source_file=self.source_file,
                ))

        # --- Phase 5: functions, with element types, defaults and docs from C++ ---
        for return_type_str, func_name, args_str in func_matches:
            return_td = make_type_desc(return_type_str)

            # Parse arguments
            arguments: list[ArgumentDesc] = []
            if args_str and args_str != "void":
                for idx, raw_arg in enumerate(args_str.split(","), start=1):
                    raw_arg = raw_arg.strip()
                    try:
                        type_part, arg_name = split_arg_decl(raw_arg)
                    except ValueError:
                        arg_name = f"arg{idx}"
                        type_part = raw_arg
                    arg_td = make_type_desc(type_part)
                    arguments.append(ArgumentDesc(name=arg_name, type=arg_td))

            meta = self.metadata.functions.get(func_name, FunctionMeta())
            for arg in arguments:
                arg_meta = meta.arguments.get(arg.name)
                if arg_meta is not None:
                    arg.type.key_type = arg_meta.key_type
                    arg.type.value_type = arg_meta.value_type
                    arg.default_value = arg_meta.default_value

            self.functions.append(FunctionDesc(
                name=func_name,
                return_type=return_td,
                arguments=arguments,
                docstring=meta.docstring,
                source_file=self.source_file,
            ))

        # --- Phase 6: error-code macros (DAQ_ERROR_CODE arithmetic) ---
        self.error_codes.extend(error_codes_in(raw_text, self.source_file))


def error_codes_in(raw_text: str, source_file: str) -> list[ErrorCodeDesc]:
    """The error codes a header defines through DAQ_ERROR_CODE arithmetic.

    Every openDAQ error header defines the ERRTYPE families it references, so
    resolving them within the file is sufficient.
    """
    families = {name: int(value, 16) for name, value in ERRTYPE_DEFINE_RE.findall(raw_text)}
    codes = [
        ErrorCodeDesc(name="OPENDAQ_SUCCESS", code=int(value, 16), source_file=source_file)
        for value in SUCCESS_DEFINE_RE.findall(raw_text)
    ]
    for name, family, code in ERROR_CODE_RE.findall(raw_text):
        if family in families:
            codes.append(ErrorCodeDesc(
                name=f"OPENDAQ_ERR_{name}",
                code=0x80000000 | (families[family] << 16) | int(code, 16),
                source_file=source_file,
            ))
    return codes


# ---------------------------------------------------------------------------
# JSONL emitter
# ---------------------------------------------------------------------------

class DataclassEncoder(json.JSONEncoder):
    """Handles dataclass serialisation, skipping None, is_const:false, pointer_depth:0."""
    def default(self, obj):
        if hasattr(obj, "__dataclass_fields__"):
            d = {}
            for field_name in obj.__dataclass_fields__:
                value = getattr(obj, field_name)
                if value is None:
                    continue
                if field_name == "is_const" and value is False:
                    continue
                if field_name == "pointer_depth" and value == 0:
                    continue
                d[field_name] = value
            return d
        return super().default(obj)


def emit_jsonl(records: Iterable[InterfaceDesc | FunctionDesc | TypedefDesc]) -> None:
    """Write one JSON object per line to stdout."""
    for rec in records:
        print(json.dumps(rec, cls=DataclassEncoder))


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def collect_headers(repo_root: Path) -> list[Path]:
    """Collect all C binding header files under bindings/c/include/."""
    include_dir = repo_root / "bindings" / "c" / "include"
    if not include_dir.is_dir():
        raise ValueError(f"No bindings/c/include/ found under {repo_root}")
    headers: list[Path] = []
    for path in sorted(include_dir.rglob("*.h")):
        # Only the path below the include directory counts: the checkout itself
        # may live under a directory named "private" (macOS /private/tmp).
        if path.name in IGNORED_FILENAMES or "private" in path.relative_to(include_dir).parts:
            continue
        headers.append(path)
    return headers


def parse_repo(repo_root: Path) -> list[InterfaceDesc | FunctionDesc | TypedefDesc | ErrorCodeDesc]:
    """Parse all headers in the repo and return a flat list of binding records."""
    headers = collect_headers(repo_root)
    if not headers:
        print(f"Warning: No headers found under {repo_root}", file=sys.stderr)
        return []

    metadata = CppMetadata.load(repo_root)
    records: list[InterfaceDesc | FunctionDesc | TypedefDesc | ErrorCodeDesc] = []
    for header_path in headers:
        try:
            rel_path = str(header_path.relative_to(repo_root))
        except ValueError:
            rel_path = str(header_path)

        raw_text = header_path.read_text(encoding="utf-8", errors="replace")
        parser = HeaderParser(source_file=rel_path, metadata=metadata)
        parser.parse(raw_text)
        records.extend(parser.interfaces)
        records.extend(parser.typedefs)
        records.extend(parser.functions)
        records.extend(parser.error_codes)

    # The C headers leave out some of the codes openDAQ's core defines, which
    # an error would then report as unknown.
    for header_path in sorted((repo_root / "core").rglob("*errors.h")):
        if "include" not in header_path.relative_to(repo_root).parts:
            continue
        raw_text = header_path.read_text(encoding="utf-8", errors="replace")
        records.extend(error_codes_in(raw_text, str(header_path.relative_to(repo_root))))

    return records


def main() -> None:
    ap = argparse.ArgumentParser(
        description="Parse openDAQ C binding headers and emit JSONL to stdout."
    )
    ap.add_argument(
        "--opendaq-repo",
        type=Path,
        required=True,
        help="Path to the root of the openDAQ repository "
        "(containing bindings/c/include/ and core/).",
    )
    ap.add_argument(
        "--kinds",
        nargs="+",
        choices=["function", "interface", "typedef", "error_code"],
        default=["function", "interface", "typedef", "error_code"],
        help="Which kinds of binding records to emit (default: all).",
    )
    args = ap.parse_args()

    records = parse_repo(args.opendaq_repo)
    kinds = set(args.kinds)
    filtered = [r for r in records if r.kind in kinds]
    emit_jsonl(filtered)


if __name__ == "__main__":
    main()
