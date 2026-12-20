#!/usr/bin/env python3
"""Checks the apps' localization: every string catalog and every Swift source under the given folders.

  Mac/scripts/check-localization.py [folder ...]     (default, run from Host/: the Mac host's folders and Apple/)

Catalogs (*.xcstrings):
  - English is the source language, and every string is in every shipped language (LANGUAGES), none left "new".
  - Keys are camelCase identifiers, kept by hand ("manual"), so Xcode generates a Swift symbol for each.
  - Every language has the same placeholders as English, by position, name and type, in every plural form.
  - A literal percent sign is written %%.
Swift sources (outside Tests):
  - No string literal holds Chinese, Japanese or Korean text: interface text lives in the catalogs.
  - No SwiftUI text initializer takes a literal with letters in it, which would be a key no catalog has.
  - Every generated symbol used, `.Table.key`, is a key of that table, called with arguments exactly when its
    English value has placeholders, so a typo shows up here and not only in Xcode.
A line that is meant to hold such text, as keywords matched against an app's own words, ends with
`// l10n: not interface text`. A file of made-up content, such as a debug build's sample data, has the line
`// l10n: no interface text in this file`, and its literals may hold any language; its other rules still hold.

Runs on Linux and macOS with the system Python; exits 1 when anything fails.
"""
from __future__ import annotations

import json
import pathlib
import re
import sys

LANGUAGES = ["en", "zh-Hans", "zh-Hant", "ja", "ru", "tr"]
PLURAL_FORMS = {
    "en": {"one", "other"},
    "zh-Hans": {"other"},
    "zh-Hant": {"other"},
    "ja": {"other"},
    "ru": {"one", "few", "many", "other"},
    "tr": {"one", "other"},
}
DEFAULT_ROOTS = ["Mac/PinnaceHost", "Mac/PinnaceCamera", "Mac/PinnaceHostKit", "Apple"]
EXEMPT = "// l10n: not interface text"
FILE_EXEMPT = "// l10n: no interface text in this file"

KEY = re.compile(r"^[a-z][A-Za-z0-9]*$")
# %%, or %[N$][(name)][flags][width][.precision][length]type
SPECIFIER = re.compile(r"%(?:%|(?:(\d+)\$)?(?:\((\w+)\))?[-+ 0#]*\d*(?:\.\d+)?(hh|h|ll|l|q|L|z|t|j)?([@dDiuUxXoOfFeEgGcCsSpaA]))")
CJK = re.compile(r"[぀-ヿ㐀-䶿一-鿿가-힯＀-￯]")
STRING_LITERAL = re.compile(r'"(?:[^"\\\n]|\\.)*"')
UI_LITERAL = re.compile(
    r'\b(?:Text|Button|Label|Toggle|Section|Menu|Picker|LabeledContent|TextField|SecureField|ContentUnavailableView)'
    r'\(\s*"(?=[^"]*[A-Za-z])|'
    r'\.(?:navigationTitle|navigationSubtitle|help|accessibilityLabel|accessibilityHint|alert|confirmationDialog)'
    r'\(\s*"(?=[^"]*[A-Za-z])'
)


def placeholders(value: str) -> list[tuple[int, str, str]] | str:
    """The value's placeholders as (position, name, type), or why they can't be read."""
    found, next_position = [], 1
    for match in SPECIFIER.finditer(value):
        if match.group(0) == "%%":
            continue
        position, name, length, kind = match.groups()
        if position is None:
            position = next_position
        next_position = int(position) + 1
        found.append((int(position), name or "", (length or "") + kind))
    stray = SPECIFIER.sub("", value)
    if "%" in stray:
        return f"a lone % in {value!r}: write %% for a percent sign"
    return sorted(found)


def forms(localization: dict) -> dict[str, str] | None:
    if "stringUnit" in localization:
        return {"": localization["stringUnit"]["value"]}
    plural = localization.get("variations", {}).get("plural")
    if plural:
        return {form: entry["stringUnit"]["value"] for form, entry in plural.items()}
    return None


def check_catalog(path: pathlib.Path, problems: list[str]) -> int:
    catalog = json.loads(path.read_text(encoding="utf-8"))
    where = str(path)
    if catalog.get("sourceLanguage") != "en":
        problems.append(f"{where}: the source language is {catalog.get('sourceLanguage')!r}, not en")
    strings = catalog.get("strings", {})
    for key, entry in strings.items():
        at = f"{where}: {key}"
        infoplist = path.name == "InfoPlist.xcstrings"
        if not infoplist and not KEY.match(key):
            problems.append(f"{at}: not a camelCase key, so its Swift symbol would be guessed")
        if not infoplist and entry.get("extractionState") != "manual":
            problems.append(f"{at}: not kept by hand (extractionState manual), so Xcode won't generate its symbol")
        localizations = entry.get("localizations", {})
        source = forms(localizations.get("en", {}))
        if source is None:
            problems.append(f"{at}: no English")
            continue
        expected = placeholders(next(iter(source.values())))
        for form, value in source.items():
            if placeholders(value) != expected:
                problems.append(f"{at}: English plural forms disagree on placeholders")
        if isinstance(expected, str):
            problems.append(f"{at}: {expected}")
            continue
        for language in LANGUAGES:
            localization = localizations.get(language)
            if localization is None:
                problems.append(f"{at}: missing {language}")
                continue
            values = forms(localization)
            if values is None:
                problems.append(f"{at}: {language} has neither a string nor plural forms")
                continue
            if "" not in values:
                missing = PLURAL_FORMS[language] - values.keys()
                if missing:
                    problems.append(f"{at}: {language} lacks the plural forms {sorted(missing)}")
            for form, value in values.items():
                state = (localization.get("stringUnit") or localization["variations"]["plural"][form]["stringUnit"])["state"]
                if state == "new" or not value.strip():
                    problems.append(f"{at}: {language} {form or 'value'} is untranslated")
                if placeholders(value) != expected:
                    problems.append(f"{at}: {language} {form} placeholders {placeholders(value)} differ from English {expected}")
    return len(strings)


def symbols(path: pathlib.Path) -> dict[str, bool]:
    """The catalog's keys, each with whether its symbol is a function (its English value has placeholders)."""
    found = {}
    for key, entry in json.loads(path.read_text(encoding="utf-8")).get("strings", {}).items():
        values = forms(entry.get("localizations", {}).get("en", {})) or {"": ""}
        found[key] = any(isinstance(placeholders(v), list) and placeholders(v) for v in values.values())
    return found


def check_symbols(line: str, at: str, tables: dict[str, dict[str, bool]], problems: list[str]) -> None:
    if not tables:
        return
    pattern = re.compile(r"\.(" + "|".join(map(re.escape, tables)) + r")\.([A-Za-z_][A-Za-z0-9_]*)(\()?")
    for table, key, call in pattern.findall(line):
        takes_arguments = tables[table].get(key)
        if takes_arguments is None:
            problems.append(f"{at}: .{table}.{key} is not a key of {table}.xcstrings")
        elif takes_arguments != bool(call):
            needs = "takes arguments" if takes_arguments else "takes no arguments"
            problems.append(f"{at}: .{table}.{key} {needs}")


def check_swift(path: pathlib.Path, tables: dict[str, dict[str, bool]], problems: list[str]) -> None:
    lines = path.read_text(encoding="utf-8").splitlines()
    sample_text = FILE_EXEMPT in (line.strip() for line in lines)
    for number, line in enumerate(lines, 1):
        if line.rstrip().endswith(EXEMPT):
            continue
        if line.lstrip().startswith(("//", "*")):
            continue
        code = line
        for literal in STRING_LITERAL.findall(code):
            if CJK.search(literal) and not sample_text:
                problems.append(f"{path}:{number}: interface text in a literal: {literal}")
                break
        if UI_LITERAL.search(code):
            problems.append(f"{path}:{number}: a literal where a catalog symbol goes: {line.strip()}")
        check_symbols(code, f"{path}:{number}", tables, problems)


def main() -> int:
    roots = [pathlib.Path(root) for root in (sys.argv[1:] or DEFAULT_ROOTS)]
    problems: list[str] = []
    catalogs = keys = sources = 0
    def files(root: pathlib.Path, pattern: str) -> list[pathlib.Path]:
        if root.is_file():
            return [root] if root.match(pattern) else []
        return sorted(path for path in root.rglob(pattern) if ".build" not in path.parts)

    tables: dict[str, dict[str, bool]] = {}
    for root in roots:
        for path in files(root, "*.xcstrings"):
            catalogs += 1
            keys += check_catalog(path, problems)
            if path.stem not in ("InfoPlist", "Localizable"):
                tables.setdefault(path.stem, {}).update(symbols(path))
    for root in roots:
        for path in files(root, "*.swift"):
            if "Tests" in path.parts:
                continue
            sources += 1
            check_swift(path, tables, problems)
    for problem in problems:
        print(problem)
    print(f"{catalogs} catalogs, {keys} strings in {len(LANGUAGES)} languages, {sources} Swift files: "
          f"{len(problems)} problems")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
