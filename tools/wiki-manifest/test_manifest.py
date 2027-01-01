"""Check wiki page sizes and manifest entries offline.

ci-full.yml lints wiki/ with sunto's wiki-lint, which requires each page's
manifest entry to carry the sha256 of the page body (after the closing ---
of the frontmatter, leading newlines stripped) and a copy of the page's
verified and sources fields. Editing a wiki page without syncing its
manifest entry turns the required "CI" check red. The linter also rejects
page bodies over 120 lines or 8192 UTF-8 bytes.
"""
import hashlib
import json
import pathlib
import unittest

WIKI = pathlib.Path(__file__).resolve().parents[2] / "wiki"


def split_page(path):
    text = path.read_text(encoding="utf-8")
    _, fm, body = text.split("---\n", 2)
    return fm, body.lstrip("\n")


def parse_frontmatter(fm):
    fields = {}
    sources = []
    in_sources = False
    for line in fm.splitlines():
        if in_sources:
            if line.startswith("  - "):
                sources.append(line[4:].strip())
                continue
            in_sources = False
        stripped = line.strip()
        if stripped.endswith(":"):
            in_sources = stripped == "sources:"
            continue
        if ":" in stripped:
            key, value = stripped.split(":", 1)
            fields[key.strip()] = value.strip()
    fields["sources"] = sources
    return fields


class ManifestTests(unittest.TestCase):
    def test_page_bodies_fit_wiki_lint_limits(self):
        for path in sorted((WIKI / "pages").glob("*.md")):
            _, body = split_page(path)
            lines = len(body.splitlines())
            size = len(body.encode("utf-8"))
            with self.subTest(page=path.name):
                self.assertTrue(
                    lines <= 120 and size <= 8192,
                    f"WK-L3: body has {lines} lines and {size} bytes. "
                    "The limits are 120 lines and 8192 bytes.",
                )

    def test_entries_are_sorted_by_id(self):
        # wiki-lint --manifest emits pages sorted by id, and WK-L10 compares
        # the committed pages list with that output, order included. A new
        # entry appended at the end instead of in id order turned the
        # required "CI" check red on PR #369 (COP-176).
        manifest = json.loads((WIKI / "manifest.json").read_text(encoding="utf-8"))
        ids = [entry["id"] for entry in manifest["pages"]]
        self.assertEqual(
            ids,
            sorted(ids),
            "wiki/manifest.json pages must be sorted by id, as wiki-lint --manifest writes them",
        )

    def test_every_entry_matches_its_page(self):
        manifest = json.loads((WIKI / "manifest.json").read_text(encoding="utf-8"))
        for entry in manifest["pages"]:
            path = WIKI / entry["path"]
            fm, body = split_page(path)
            body_hash = "sha256:" + hashlib.sha256(body.encode()).hexdigest()
            fields = parse_frontmatter(fm)
            with self.subTest(page=entry["id"]):
                self.assertEqual(
                    body_hash,
                    entry["hash"],
                    "manifest hash is stale; sync wiki/manifest.json after editing "
                    + entry["path"],
                )
                self.assertEqual(
                    entry["verified_commit"],
                    fields["commit"],
                    "manifest verified_commit does not match the page frontmatter",
                )
                self.assertEqual(
                    entry["verified_date"],
                    fields["date"],
                    "manifest verified_date does not match the page frontmatter",
                )
                self.assertEqual(
                    entry["sources"],
                    fields["sources"],
                    "manifest sources do not match the page frontmatter",
                )


if __name__ == "__main__":
    unittest.main()
