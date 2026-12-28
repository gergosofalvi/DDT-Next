#!/usr/bin/env python3
"""Write crates/ddt-app/lang/<code>/LC_MESSAGES/ddt-app.po from the strings
in the sources (@tr("...") in .slint, tr("...")/trf("...") in Rust) and the
translation tables in this folder:
every *.json here maps language -> {English text: translation}.
Checks that every language has every string with the same {} placeholders.
later.json lists English texts that cannot be reached while CLIP mode is
read-only; they may stay untranslated until its writing is switched on."""
import glob, json, os, re, sys
here = os.path.dirname(os.path.abspath(__file__))
root = os.path.dirname(os.path.dirname(here))
strings = []
def add(s):
    s = bytes(s, "utf-8").decode("unicode_escape").encode("latin-1").decode("utf-8") if "\\" in s else s
    if s not in strings:
        strings.append(s)
for f in sorted(glob.glob(os.path.join(root, "crates/ddt-app/ui/*.slint"))):
    for m in re.finditer(r'@tr\("((?:[^"\\]|\\.)*)"', open(f, encoding="utf-8").read()):
        add(m.group(1))
for f in sorted(glob.glob(os.path.join(root, "crates/ddt-app/src/*.rs"))):
    for m in re.finditer(r'\btrf?\(\s*"((?:[^"\\]|\\.)*)"', open(f, encoding="utf-8").read()):
        add(m.group(1))
T = {}
for f in sorted(os.listdir(here)):
    if f.endswith(".json") and f != "later.json":
        for lang, table in json.load(open(os.path.join(here, f), encoding="utf-8")).items():
            T.setdefault(lang, {}).update(table)
later = json.load(open(os.path.join(here, "later.json"), encoding="utf-8"))
def esc(s): return s.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")
ok = True
for lang, tr in sorted(T.items()):
    missing = [s for s in strings if s not in tr and s not in later]
    if missing:
        ok = False
        print(f"{lang}: {len(missing)} missing, e.g. {missing[:3]}")
    for s in strings:
        t = tr.get(s)
        if t is not None and (s.count("{}") != t.count("{}") or (s.startswith("  ") != t.startswith("  "))):
            print(f"{lang}: placeholder/indent mismatch: {s!r} -> {t!r}"); ok = False
    d = os.path.join(root, "crates/ddt-app/lang", lang, "LC_MESSAGES"); os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, "ddt-app.po"), "w", encoding="utf-8") as f:
        f.write(f'msgid ""\nmsgstr ""\n"Content-Type: text/plain; charset=UTF-8\\n"\n"Language: {lang}\\n"\n\n')
        for s in strings:
            if s in tr:
                f.write(f'msgid "{esc(s)}"\nmsgstr "{esc(tr[s])}"\n\n')
with open(os.path.join(root, "crates/ddt-app/lang/ddt-app.pot"), "w", encoding="utf-8") as f:
    f.write('msgid ""\nmsgstr ""\n"Content-Type: text/plain; charset=UTF-8\\n"\n\n')
    for s in strings: f.write(f'msgid "{esc(s)}"\nmsgstr ""\n\n')
print(len(T), "languages,", len(strings), "strings", "OK" if ok else "WITH ERRORS")
sys.exit(0 if ok else 1)
