"""Focused contracts for the static design export importer."""

import base64
import gzip
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


spec = importlib.util.spec_from_file_location(
    "import_design_export", Path(__file__).with_name("import-design-export.py")
)
importer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(importer)
A = "00000000-0000-0000-0000-000000000001"
B = "00000000-0000-0000-0000-000000000002"


def html(scripts):
    return ('<!DOCTYPE html>\n<html data-theme="dark"><head><title>Design</title>'
            '<style>body { color: red; }</style></head><body>'
            + scripts + '</body></html>\n')


def resource(code, compressed=True):
    raw = code.encode()
    if compressed:
        raw = gzip.compress(raw, mtime=0)
    return dict(mime="text/javascript", compressed=compressed,
                data=base64.b64encode(raw).decode())


def bundle(template, manifest, **sections):
    sections = {"manifest": manifest, "template": template, **sections}
    return html(''.join(f'<script type="__bundler/{key}">'
                        + json.dumps(value).replace('</', '<\\/') + '</script>'
                        for key, value in sections.items()))


class NormalizeTests(unittest.TestCase):
    def test_order_attributes_and_template_preserved(self):
        before = ('<script src="https://cdn.example/react.js" crossorigin="anonymous">'
                  '</script><script type="text/babel" data-presets="react" '
                  f'src="{B}" data-plugins="transform-modules-umd"></script>'
                  f'<script src="{A}"></script><script>selectViewAndTheme();</script>')
        template = html(before)
        manifest = {A: resource('first();'), B: resource('second();', False)}
        result = importer.normalize(bundle(template, manifest))
        self.assertEqual(result, importer.normalize(bundle(template, dict(reversed(list(manifest.items()))))))
        self.assertLess(result.index('second();'), result.index('first();'))
        self.assertIn('type="text/babel" data-presets="react" data-plugins="transform-modules-umd"', result)
        self.assertIn('<!-- resource-001 -->', result)
        self.assertIn('<script>selectViewAndTheme();</script>', result)
        self.assertEqual(template.split('<body>')[0], result.split('<body>')[0])
        self.assertIn('src="https://cdn.example/react.js" crossorigin="anonymous"', result)
        self.assertEqual(result, importer.normalize(result))

    def test_uuid_churn_does_not_change_output(self):
        one = importer.normalize(bundle(html(f'<script src="{A}"></script>'), {A: resource('ok();')}))
        two = importer.normalize(bundle(html(f'<script src="{B}"></script>'), {B: resource('ok();')}))
        self.assertEqual(one, two)

    def test_escape_closing_script_and_normalize_lf(self):
        result = importer.normalize(bundle(html(f'<script src="{A}"></script>'), {
            A: resource('const s = "</ScRiPt>";\r\nnext();')
        }))
        self.assertIn('"<\\/ScRiPt>";\nnext();', result)
        self.assertEqual(result.count('</script>'), 1)
        self.assertNotIn('\r', result)

    def test_plain_html(self):
        source = html('<script>const x = 1;</script>')
        self.assertEqual(importer.normalize(source.replace('\n', '\r\n')), source)

    def test_missing_reference(self):
        with self.assertRaisesRegex(ValueError, 'Missing resource'):
            importer.normalize(bundle(html(f'<script src="{A}"></script>'), {}))

    def test_named_scripts_inline_and_named_assets_are_returned(self):
        png = dict(mime="image/png", compressed=False,
                   data=base64.b64encode(b"\x89PNG-bytes").decode())
        template = html(f'<img src="components/logo.png"><script src="{A}"></script>')
        named = [{"id": "packed-file:app.jsx", "uuid": A},
                 {"id": "packed-file:components/logo.png", "uuid": B}]
        result, assets = importer.normalize_export(
            bundle(template, {A: resource('app();'), B: png}, ext_resources=named))
        self.assertIn('app();', result)
        self.assertIn('<img src="components/logo.png">', result)
        self.assertEqual(assets, {"components/logo.png": b"\x89PNG-bytes"})
        # Same bytes when named sections change order.
        again, _ = importer.normalize_export(
            bundle(template, {B: png, A: resource('app();')}, ext_resources=named[::-1]))
        self.assertEqual(result, again)
        # normalize() returns only HTML, so it refuses to drop the asset.
        with self.assertRaisesRegex(ValueError, 'file assets'):
            importer.normalize(bundle(template, {A: resource('app();'), B: png},
                                      ext_resources=named))
        # Named scripts alone still normalize.
        self.assertEqual(importer.normalize(bundle(
            html(f'<script src="{A}"></script>'), {A: resource('app();')},
            ext_resources=[named[0]])), importer.normalize(bundle(
                html(f'<script src="{A}"></script>'), {A: resource('app();')})))

    def test_integrity_is_verified_before_inlining(self):
        code = 'vendored();\n'
        digest = base64.b64encode(importer.hashlib.sha384(code.encode()).digest()).decode()
        opening = f'<script src="{A}" integrity="sha384-{digest}" crossorigin="anonymous"></script>'
        result = importer.normalize(bundle(html(opening), {A: resource(code)}))
        self.assertIn('vendored();', result)
        self.assertNotIn('integrity=', result)
        self.assertIn('crossorigin="anonymous"', result)
        for bad in (f'sha384-{"A" * 64}', 'md5-abc', ''):
            with self.subTest(integrity=bad), self.assertRaisesRegex(ValueError, 'integrity'):
                importer.normalize(bundle(
                    html(f'<script src="{A}" integrity="{bad}"></script>'),
                    {A: resource(code)}))
        with self.assertRaisesRegex(ValueError, 'external-only'):
            importer.normalize(bundle(html(f'<script async src="{A}"></script>'),
                                      {A: resource(code)}))

    def test_embedded_library_maps_back_to_reference_cdn_tag(self):
        cdn = ('<script src="https://unpkg.com/react@18.3.1/umd/react.development.js" '
               'integrity="sha384-REF" crossorigin="anonymous">')
        tags = importer.cdn_script_tags(html(cdn + '</script>'))
        self.assertEqual(tags, {'sha384-REF': cdn})
        # The embedded copy carries the same (here unverifiable) integrity value.
        embedded = f'<script src="{A}" integrity="sha384-REF" crossorigin="anonymous"></script>'
        result = importer.normalize(bundle(html(embedded), {A: resource('react();')}), tags)
        self.assertIn(cdn + '</script>', result)
        self.assertNotIn('react();', result)
        # Without the reference the mismatching hash still fails.
        with self.assertRaisesRegex(ValueError, 'integrity'):
            importer.normalize(bundle(html(embedded), {A: resource('react();')}))
        with self.assertRaisesRegex(ValueError, 'Ambiguous'):
            importer.cdn_script_tags(html(cdn + '</script>' + cdn.replace('react.development', 'other')
                                          + '</script>'))

    def test_unsafe_or_unresolved_named_resources(self):
        png = dict(mime="image/png", compressed=False, data=base64.b64encode(b"x").decode())
        cases = [
            [{"id": "packed-file:../escape.png", "uuid": B}],
            [{"id": "packed-file:/abs.png", "uuid": B}],
            [{"id": "packed-file:a//b.png", "uuid": B}],
            [{"id": "packed-file:a\\b.png", "uuid": B}],
            [{"id": "other:logo.png", "uuid": B}],
            [{"id": "packed-file:logo.png", "uuid": "00000000-0000-0000-0000-000000000009"}],
            [{"id": "packed-file:logo.png", "uuid": B, "extra": 1}],
            [{"id": "packed-file:logo.png", "uuid": B}, {"id": "packed-file:logo.png", "uuid": B}],
            {"id": "packed-file:logo.png", "uuid": B},
        ]
        for named in cases:
            with self.subTest(named=named), self.assertRaises(ValueError):
                importer.normalize_export(bundle(html(''), {B: png}, ext_resources=named))
        # An unnamed asset and an asset used as a script source both fail.
        with self.assertRaises(ValueError):
            importer.normalize_export(bundle(html(''), {B: png}))
        with self.assertRaises(ValueError):
            importer.normalize_export(bundle(
                html(f'<script src="{B}"></script>'), {B: png},
                ext_resources=[{"id": "packed-file:logo.png", "uuid": B}]))
        # Script-only MIME types other than images stay unsupported.
        with self.assertRaises(ValueError):
            importer.normalize_export(bundle(
                html(''), {B: {**png, 'mime': 'text/css'}},
                ext_resources=[{"id": "packed-file:site.css", "uuid": B}]))

    def test_assets_must_be_images_inside_the_asset_directories(self):
        png = dict(mime="image/png", compressed=False, data=base64.b64encode(b"x").decode())
        for path in ("logo.png", "fixtures/logo.png", "crystal-forge.html",
                     "components/crystal-forge.html", "components/logo.json",
                     "assets/logo.svg"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                importer.normalize_export(bundle(
                    html(''), {B: png},
                    ext_resources=[{"id": f"packed-file:{path}", "uuid": B}]))
        for path in ("components/logo.png", "assets/icons/Logo.PNG"):
            _, assets = importer.normalize_export(bundle(
                html(''), {B: png}, ext_resources=[{"id": f"packed-file:{path}", "uuid": B}]))
            self.assertEqual(list(assets), [path])

    def test_targets_cannot_reach_canonical_files_through_links(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            output = root / "crystal-forge.html"
            output.write_text("canonical")
            (root / "fixtures").mkdir()
            # A link that turns an asset directory into the fixtures directory.
            (root / "components").symlink_to(root / "fixtures", target_is_directory=True)
            with self.assertRaisesRegex(ValueError, "outside the asset directories"):
                importer.asset_targets(output, {"components/logo.png": b"x"})
            (root / "components").unlink()
            (root / "components").symlink_to(output)
            with self.assertRaises(ValueError):
                importer.asset_targets(output, {"components/logo.png": b"x"})
            (root / "components").unlink()
            (root / "assets" / "logo.png").mkdir(parents=True)
            with self.assertRaisesRegex(ValueError, "non-file"):
                importer.asset_targets(output, {"assets/logo.png": b"x"})
            self.assertEqual(
                importer.asset_targets(output, {"components/logo.png": b"x"}),
                {"components/logo.png": (root / "components" / "logo.png").resolve()})

    def test_rejected_import_leaves_existing_files_unchanged(self):
        png = dict(mime="image/png", compressed=False, data=base64.b64encode(b"new").decode())
        export = bundle(html('<img src="components/logo.png">'), {B: png},
                        ext_resources=[{"id": "packed-file:components/logo.png", "uuid": B}])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "export.html"
            source.write_text(export)
            design = root / "design"
            (design / "fixtures").mkdir(parents=True)
            output = design / "crystal-forge.html"
            output.write_text("canonical html")
            fixture = design / "fixtures" / "crystal-forge.fixtures.json"
            fixture.write_text('{"canonical": true}')
            (design / "components").symlink_to(design / "fixtures", target_is_directory=True)
            before = {path: path.read_bytes() for path in design.rglob("*") if path.is_file()}

            result = subprocess.run(
                [sys.executable, str(Path(importer.__file__)), str(source), str(output)],
                capture_output=True, text=True, check=False)

            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("Import failed", result.stderr)
            after = {path: path.read_bytes() for path in design.rglob("*") if path.is_file()}
            self.assertEqual(after, before)

    def test_unsupported_or_malformed_shapes(self):
        cases = [
            bundle(html(''), {}, ext_resources=["external"]),
            bundle(html(''), {}, page_order=[A]),
            bundle(html('<iframe src="about:blank"></iframe>'), {}),
            bundle(html(''), {A: resource('unused();')}),
            bundle(html(''), {A: {**resource('x'), 'mime': 'text/css'}}),
            bundle(html(''), {A: {**resource('x'), 'data': 'not base64!'}}),
            bundle(html(''), {A: {**resource('x'), 'data': 'eA=='}}),
            bundle(html(''), []),
            bundle({}, {}),
            html('<script src="local.js"></script>'),
            html('<script type="__bundler/manifest">{}</script>'),
            html('<script type="__bundler/manifest">{"x":1,"x":2}</script>'),
            bundle(html(f'<script defer src="{A}"></script>'), {A: resource('x')}),
            'not html',
        ]
        for source in cases:
            with self.subTest(source=source), self.assertRaises(ValueError):
                importer.normalize(source)


if __name__ == '__main__':
    unittest.main()
