#!/usr/bin/env python3
"""Normalize the single-page design export without executing its payload.

Embedded JavaScript resources are inlined in template order. Since the
2026-12-23 export, `__bundler/ext_resources` names packed files
(`packed-file:<relative path>`) that the export's loader exposes to the page
as `window.__resources`. A named JavaScript resource is still inlined through
its script `src`. A named non-JavaScript resource (for example
`components/cf-logo.png`) is returned as a file asset that `main` writes next
to the output, at its relative path. Assets must be images in `ASSET_DIRS`
with a suffix that matches their MIME type, so an import can never replace
the HTML, the fixtures or another canonical file; every target is checked
before anything is written. The template's packed-page shim leaves
relative references unchanged when `window.__resources` is absent, so the
browser loads such an asset from that file.

CDN references stay intact. Unnamed non-JavaScript resources, unsafe asset
paths, nested pages and other unsupported shapes fail rather than losing
export behavior. Template text is preserved apart from script inlining and
UTF-8/LF normalization.
"""

import argparse
import base64
import gzip
import hashlib
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import zlib


UUID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\Z")
PACKED_FILE = "packed-file:"
# A relative path of plain segments; no absolute paths, `..`, backslashes or
# empty segments, so an asset can only land below the output directory.
ASSET_PATH = re.compile(r"(?:[A-Za-z0-9_-][A-Za-z0-9._-]*/)*[A-Za-z0-9_-][A-Za-z0-9._-]*\Z")
ASSET_MIMES = {"image/png", "image/jpeg", "image/svg+xml", "image/webp", "image/gif"}
# File name suffixes accepted for each asset MIME type. A matching image
# suffix keeps an asset from replacing the HTML, the fixtures or other
# canonical files next to the output.
ASSET_SUFFIXES = {
    "image/png": (".png",),
    "image/jpeg": (".jpg", ".jpeg"),
    "image/svg+xml": (".svg",),
    "image/webp": (".webp",),
    "image/gif": (".gif",),
}
# Directories below the output directory that may receive assets. Exports
# name assets by their component path; extend this list when a new export
# uses another directory, after checking that nothing canonical lives there.
ASSET_DIRS = ("assets/", "components/")
ATTRIBUTE_SRC = re.compile(r'\bsrc="([^"]+)"')
ATTRIBUTE = re.compile(
    r'''\s+(?P<name>[^\s=/>]+)(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?'''
)


class Document(HTMLParser):
    """Locate script spans without serializing or reformatting the template."""

    def __init__(self, text):
        super().__init__(convert_charrefs=False)
        self.text = text
        self.lines = [0] + [m.end() for m in re.finditer("\n", text)]
        self.scripts = []
        self.current = None
        self.tags = set()
        self.feed(text)
        self.close()
        if self.current:
            raise ValueError("Unclosed script")

    def position(self):
        line, column = self.getpos()
        return self.lines[line - 1] + column

    def handle_starttag(self, tag, attrs):
        self.tags.add(tag)
        if tag in {"iframe", "frame", "frameset", "object", "embed"}:
            raise ValueError("Nested pages/embedded documents are unsupported")
        if tag == "script":
            if len(dict(attrs)) != len(attrs):
                raise ValueError("Duplicate script attributes")
            start = self.position()
            opening = self.get_starttag_text()
            self.current = (start, start + len(opening), opening, dict(attrs))

    def handle_startendtag(self, tag, attrs):
        if tag == "script":
            raise ValueError("Self-closing script is unsupported")
        self.handle_starttag(tag, attrs)

    def handle_endtag(self, tag):
        if tag == "script" and self.current:
            start, body, opening, attrs = self.current
            end = self.position()
            close = self.text.index(">", end) + 1
            self.scripts.append((start, close, opening, attrs, self.text[body:end]))
            self.current = None


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"Duplicate JSON key: {key}")
        result[key] = value
    return result



def verify_integrity(value, raw, src):
    """Raise ValueError unless one Subresource Integrity hash matches `raw`.

    Accepts the `sha256`, `sha384` and `sha512` forms. Unknown forms or no
    match fail, so an inlined script never loses a declared integrity check.
    """
    supported = False
    for token in (value or "").split():
        algorithm, _, expected = token.partition("-")
        if algorithm not in {"sha256", "sha384", "sha512"}:
            continue
        supported = True
        digest = base64.b64encode(hashlib.new(algorithm, raw).digest()).decode()
        if digest == expected.split("?")[0]:
            return
    reason = "does not match" if supported else "has no supported hash"
    raise ValueError(f"Script integrity {reason}: {src}")



def cdn_script_tags(reference):
    """Return {integrity: opening tag} for CDN scripts in a reference HTML file.

    Only `<script src="https://..." integrity="...">` tags count. A duplicate
    integrity value with different tags is ambiguous and fails.
    """
    tags = {}
    for _, _, opening, attrs, _ in Document(lf(reference)).scripts:
        src = attrs.get("src") or ""
        integrity = attrs.get("integrity")
        if src.startswith("https://") and integrity:
            if tags.get(integrity, opening) != opening:
                raise ValueError(f"Ambiguous CDN integrity in reference: {integrity}")
            tags[integrity] = opening
    return tags


def lf(text):
    return text.replace("\r\n", "\n").replace("\r", "\n")


def normalize(source, cdn_tags=None):
    """Return deterministic HTML, or raise ValueError for unsupported input.

    Raises ValueError when the export carries file assets, because this
    function returns only the HTML and must not drop them silently; use
    `normalize_export` for such exports.
    """
    result, assets = normalize_export(source, cdn_tags)
    if assets:
        raise ValueError("Export has file assets: " + ", ".join(sorted(assets)))
    return result


def named_resources(entries, resources):
    """Validate `__bundler/ext_resources`; return {resource UUID: relative path}.

    Every entry is exactly {"id": "packed-file:<path>", "uuid": <manifest ID>}.
    Paths and UUIDs are unique and every UUID resolves to the manifest.
    """
    if not isinstance(entries, list):
        raise ValueError("Expected a list of named resources")
    names = {}
    for entry in entries:
        if (not isinstance(entry, dict) or set(entry) != {"id", "uuid"}
                or not isinstance(entry["id"], str)
                or not entry["id"].startswith(PACKED_FILE)):
            raise ValueError(f"Unsupported named resource: {entry!r}")
        path = entry["id"][len(PACKED_FILE):]
        if not ASSET_PATH.fullmatch(path):
            raise ValueError(f"Unsafe named resource path: {path!r}")
        if entry["uuid"] not in resources:
            raise ValueError(f"Unresolved named resource: {entry['id']}")
        if entry["uuid"] in names or path in names.values():
            raise ValueError(f"Duplicate named resource: {entry['id']}")
        names[entry["uuid"]] = path
    return names


def check_asset_path(path, mime):
    """Reject an asset path outside `ASSET_DIRS` or with a wrong suffix."""
    if not path.startswith(ASSET_DIRS):
        raise ValueError(f"Asset {path} is outside the asset directories {', '.join(ASSET_DIRS)}")
    if not path.lower().endswith(ASSET_SUFFIXES[mime]):
        raise ValueError(f"Asset {path} does not have a {mime} file name suffix")


def asset_targets(output, assets):
    """Return {relative path: absolute target} after checking every target.

    Runs before anything is written, so a rejected export changes no file.
    Each target must resolve (symbolic links followed) to a path below the
    output directory that is still inside `ASSET_DIRS`, must not be the output
    file, must not be an existing directory or other non-file, and must not
    coincide with another asset's target.
    """
    root = output.parent.resolve()
    destination = output.resolve()
    targets = {}
    for path in sorted(assets):
        target = (root / path).resolve()
        if not target.is_relative_to(root):
            raise ValueError(f"Asset path leaves the output directory: {path}")
        if not target.relative_to(root).as_posix().startswith(ASSET_DIRS):
            raise ValueError(f"Asset {path} resolves outside the asset directories")
        if target == destination:
            raise ValueError(f"Asset {path} would overwrite the output file")
        if target.exists() and not target.is_file():
            raise ValueError(f"Asset {path} would replace a non-file")
        if target in targets.values():
            raise ValueError(f"Asset {path} collides with another asset")
        targets[path] = target
    return targets


def normalize_export(source, cdn_tags=None):
    """Return (deterministic HTML, {relative path: bytes}) for an export.

    Resource labels follow template order, never manifest order or bundle UUIDs.
    Already standalone HTML is accepted unchanged except for LF normalization.
    File assets are the named non-JavaScript resources; the caller writes
    them next to the HTML.

    `cdn_tags` maps an `integrity` value to a CDN script opening tag (see
    `cdn_script_tags`). An embedded script whose `integrity` equals a key is
    replaced by that CDN tag instead of being inlined, so libraries stay CDN
    references as in the canonical reference. Other embedded scripts with
    `integrity` must verify against their bytes before inlining.
    """
    source = lf(source)
    document = Document(source)
    bundle = {}
    for _, _, _, attrs, body in document.scripts:
        kind = attrs.get("type") or ""
        if kind.startswith("__bundler/"):
            if kind in bundle:
                raise ValueError(f"Duplicate bundle section: {kind}")
            bundle[kind] = json.loads(body, object_pairs_hook=unique_object)
    resources = {}
    names = {}
    template = source
    if bundle:
        required = {"__bundler/manifest", "__bundler/template"}
        allowed = required | {"__bundler/ext_resources", "__bundler/page_order"}
        if not required <= bundle.keys() or bundle.keys() - allowed:
            raise ValueError("Missing or unsupported bundle sections")
        if bundle.get("__bundler/page_order", []) != []:
            raise ValueError("Unsupported external resources/nested pages: __bundler/page_order")
        resources = bundle["__bundler/manifest"]
        template = bundle["__bundler/template"]
        if not isinstance(resources, dict) or not isinstance(template, str):
            raise ValueError("Expected an object manifest and string template")
        names = named_resources(bundle.get("__bundler/ext_resources", []), resources)
        template = lf(template)
    document = Document(template)
    if not {"html", "head", "body"} <= document.tags or not re.match(
        r"\s*<!doctype html\s*>", template, re.I
    ):
        raise ValueError("Expected a complete HTML document")
    decoded = {}
    original = {}
    assets = {}
    for key, resource in resources.items():
        if not UUID.fullmatch(key):
            raise ValueError(f"Unsupported resource ID: {key}")
        if (not isinstance(resource, dict)
                or set(resource) != {"mime", "compressed", "data"}
                or type(resource["compressed"]) is not bool
                or not isinstance(resource["data"], str)):
            raise ValueError(f"Unsupported resource shape: {key}")
        # Only a named resource may be a file asset; an unnamed one has no
        # path the page could load it from.
        script = resource["mime"] == "text/javascript"
        if not script and not (key in names and resource["mime"] in ASSET_MIMES):
            raise ValueError(f"Unsupported resource shape: {key}")
        try:
            raw = base64.b64decode(resource["data"], validate=True)
            if resource["compressed"]:
                raw = gzip.decompress(raw)
            if script:
                decoded[key] = lf(raw.decode("utf-8"))
                original[key] = raw
            else:
                check_asset_path(names[key], resource["mime"])
                assets[names[key]] = raw
        except (ValueError, OSError, EOFError, zlib.error) as error:
            raise ValueError(f"Invalid resource {key}: {error}") from error
    cdn_tags = cdn_tags or {}
    used = set()
    pieces = []
    inlined = 0
    cursor = 0
    for start, end, opening, attrs, body in document.scripts:
        src = attrs.get("src")
        if (attrs.get("type") or "").startswith("__bundler/"):
            raise ValueError("Nested bundle template is unsupported")
        if src is None:
            if "src" in attrs:
                raise ValueError("Script src requires a value")
            continue
        if src.startswith(("https://", "http://", "//")):
            continue
        if src not in decoded:
            raise ValueError(f"Missing resource or unsupported script src: {src}")
        if body.strip():
            raise ValueError(f"Resource script also has inline content: {src}")
        # External-only semantics cannot be retained when the script is inline.
        if {"async", "defer"} & attrs.keys():
            raise ValueError(f"Unsupported external-only script attributes: {src}")
        used.add(src)
        # A library that the canonical reference loads from a CDN stays a CDN
        # reference with the same URL and integrity hash.
        if attrs.get("integrity") in cdn_tags:
            pieces.append(template[cursor:start] + cdn_tags[attrs["integrity"]] + "</script>")
            cursor = end
            continue
        # SECURITY: An inline script ignores `integrity`. Verify the hash
        # against the exported bytes here instead, and drop the attribute
        # only after it matched.
        if "integrity" in attrs:
            verify_integrity(attrs["integrity"], original[src], src)
        inlined += 1
        label = f"resource-{inlined:03d}"
        code = re.sub(r"</script", lambda match: "<\\/" + match[0][2:],
                      decoded[src], flags=re.I)
        opening = ATTRIBUTE.sub(
            lambda match: "" if match["name"].lower() in {"src", "integrity"} else match[0],
            opening,
        )
        pieces.append(template[cursor:start] + f"<!-- {label} -->\n"
                      + opening + "\n" + code
                      + "\n</script>")
        cursor = end
    if decoded.keys() - used:
        raise ValueError("Unused resources: " + ", ".join(sorted(decoded.keys() - used)))
    return "".join(pieces) + template[cursor:], assets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--cdn-reference", type=Path,
        help="HTML whose CDN script tags embedded libraries map back to "
             "(default: the existing output file)")
    args = parser.parse_args()
    try:
        reference = args.cdn_reference or (args.output if args.output.exists() else None)
        cdn_tags = cdn_script_tags(reference.read_text(encoding="utf-8")) if reference else {}
        result, assets = normalize_export(args.source.read_text(encoding="utf-8"), cdn_tags)
        for integrity, opening in sorted(cdn_tags.items()):
            if opening in result:
                print("cdn: " + ATTRIBUTE_SRC.search(opening)[1])
        targets = asset_targets(args.output, assets)
        # Write only after every path is validated, so a rejected export
        # changes nothing.
        args.output.write_bytes(result.encode("utf-8"))
        for path, target in targets.items():
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(assets[path])
            print(f"asset: {path} ({len(assets[path])} bytes)")
    except (ValueError, OSError) as error:
        parser.exit(1, f"Import failed: {error}\n")


if __name__ == "__main__":
    main()
