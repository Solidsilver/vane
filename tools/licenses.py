"""Writes THIRD_PARTY_LICENSES.txt: the license texts of every Rust crate built into Vane.

Run after changing dependencies:  sh cargo.sh fetch, then in the same container
  docker run --rm -v vane-cargo:/root/.cargo/registry -v "$PWD:/src" -w /src vane-build python3 tools/licenses.py
"""
import collections, json, pathlib, subprocess

NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT")
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "aarch64-unknown-linux-musl"]))
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# Only what ends up in the program, not build tools
todo, used = list(meta["workspace_members"]), set()
while todo:
    at = todo.pop()
    if at in used:
        continue
    used.add(at)
    for d in nodes[at]["deps"]:
        if any(k["kind"] is None for k in d["dep_kinds"]):
            todo.append(d["pkg"])

texts, listed, bare = collections.defaultdict(list), [], []
for p in sorted((packages[i] for i in used), key=lambda p: (p["name"], p["version"])):
    if p["source"] is None:
        continue
    name = f"{p['name']} {p['version']}"
    listed.append(f"{name}: {p['license'] or 'see its license file'}, {p['repository'] or p['homepage'] or ''}")
    root = pathlib.Path(p["manifest_path"]).parent
    files = [f for f in sorted(root.rglob("*")) if f.is_file() and f.name.upper().startswith(NAMES)
             and f.suffix.lower() not in (".rs", ".py", ".go")]
    for f in files:
        texts[f.read_text("utf-8", "replace").strip()].append(name)
    if not files:
        bare.append(name)

rule = "\n\n" + "=" * 80 + "\n"
out = "Vane contains these Rust crates. Their license texts follow.\n\n" + "\n".join(listed)
if bare:
    out += "\n\nThese ship no license file. The license named above applies:\n" + "\n".join(bare)
for text, names in sorted(texts.items(), key=lambda t: t[1][0]):
    out += rule + "\n".join(dict.fromkeys(names)) + "\n\n" + text
(pathlib.Path(__file__).parent.parent / "THIRD_PARTY_LICENSES.txt").write_text(out + "\n")
print(len(listed), "crates,", len(texts), "texts,", len(out) // 1024, "KB; no file:", bare)
