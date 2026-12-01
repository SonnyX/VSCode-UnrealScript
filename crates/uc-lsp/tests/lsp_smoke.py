#!/usr/bin/env python3
"""Drive uc-lsp over stdio against a source tree: uc-lsp-smoke <server> <Src> <file relative to Src>"""
import json, subprocess, sys, time, os, threading, queue, tempfile, pathlib

server, root, rel = sys.argv[1:4]
p = subprocess.Popen([server], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
q = queue.Queue()
def reader():
    f = p.stdout
    while True:
        h = {}
        line = f.readline()
        if not line: return
        while line.strip():
            k, v = line.decode().split(":", 1); h[k.lower()] = v.strip(); line = f.readline()
        body = f.read(int(h["content-length"]))
        q.put(json.loads(body))
threading.Thread(target=reader, daemon=True).start()
nid = [0]
def send(m):
    b = json.dumps(m).encode()
    p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(b) + b); p.stdin.flush()
pending = {}
def req(method, params, timeout=60):
    nid[0] += 1; i = nid[0]
    t = time.time()
    send({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
    while True:
        m = q.get(timeout=timeout)
        if m.get("id") == i and "method" not in m:
            return m.get("result", m.get("error")), (time.time() - t) * 1000
        handle(m)
notes = []
def handle(m):
    if "method" in m and "id" in m:  # server->client request
        send({"jsonrpc": "2.0", "id": m["id"], "result": None})
    elif m.get("method") == "$/progress":
        notes.append(("progress", m["params"]["value"]))
    elif m.get("method") == "textDocument/publishDiagnostics":
        notes.append(("diag", m["params"]["uri"], len(m["params"]["diagnostics"])))
    elif m.get("method") in ("window/logMessage", "window/showMessage"):
        notes.append(("log", m["params"]["message"]))
uri_root = pathlib.Path(os.path.abspath(root)).as_uri()
t0 = time.time()
r, ms = req("initialize", {"processId": None, "rootUri": uri_root, "capabilities": {"workspace": {"semanticTokens": {"refreshSupport": True}}}, "workspaceFolders": [{"uri": uri_root, "name": "Src"}]})
send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
path = os.path.join(os.path.abspath(root), rel)
uri = pathlib.Path(path).as_uri()
text = open(path, "rb").read().decode("latin-1")
send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {"uri": uri, "languageId": "unrealscript", "version": 1, "text": text}}})
# wait for index end
while True:
    m = q.get(timeout=120); handle(m)
    if any(n[0] == "progress" and n[1].get("kind") == "end" for n in notes): break
print("index done after %.0f ms: %s" % ((time.time() - t0) * 1000, [n for n in notes if n[0] == "progress" and n[1]["kind"] == "end"]))
lines = text.split("\n")
def pos_of(needle, nth=0, delta=0):
    k = -1
    for _ in range(nth + 1):
        k = text.index(needle, k + 1)
    k += delta
    line = text.count("\n", 0, k); col = k - (text.rfind("\n", 0, k) + 1)
    return {"line": line, "character": col}
td = {"uri": uri}
for needle in sys.argv[4:]:
    pos = pos_of(needle, 0, 1)
    r, ms = req("textDocument/hover", {"textDocument": td, "position": pos})
    print("\n## hover %r (%.1f ms)\n%s" % (needle, ms, (r or {}).get("contents", {}).get("value", r) if r else r))
    r, ms = req("textDocument/definition", {"textDocument": td, "position": pos})
    print("definition (%.1f ms): %s" % (ms, r and (r["uri"].split("/Src/")[-1], r["range"]["start"]["line"] + 1)))
    r, ms = req("textDocument/references", {"textDocument": td, "position": pos, "context": {"includeDeclaration": True}})
    print("references (%.1f ms): %d" % (ms, len(r or [])))
r, ms = req("textDocument/semanticTokens/full", {"textDocument": td})
print("\nsemantic tokens full: %d tokens in %.1f ms" % (len(r["data"]) // 5, ms))
r, ms = req("textDocument/semanticTokens/range", {"textDocument": td, "range": {"start": {"line": 100, "character": 0}, "end": {"line": 160, "character": 0}}})
print("semantic tokens range (60 lines): %d tokens in %.1f ms" % (len(r["data"]) // 5, ms))
r, ms = req("textDocument/documentSymbol", {"textDocument": td})
print("document symbols: %d children in %.1f ms" % (len(r[0].get("children", [])) if r else 0, ms))
r, ms = req("textDocument/foldingRange", {"textDocument": td})
print("folding ranges: %d in %.1f ms" % (len(r), ms))
r, ms = req("workspace/symbol", {"query": "Vehic"})
print("workspace symbols 'Vehic': %d in %.1f ms" % (len(r), ms))
r, ms = req("textDocument/codeAction", {"textDocument": td, "range": {"start": pos_of("class "), "end": pos_of("class ")}, "context": {"diagnostics": []}})
print("code actions on class line (%.1f ms): %s" % (ms, [(a["title"], a.get("disabled")) for a in r]))
for a in r:
    if a.get("data"):
        rr, ms = req("codeAction/resolve", a)
        edits = sum(len(v) for v in rr["edit"]["changes"].values())
        print("resolved fold in %.1f ms: %d edits; %s" % (ms, edits, [n for n in notes if n[0] == "log"][-1]))
        json.dump(rr, open(os.path.join(tempfile.gettempdir(), "fold.json"), "w"), indent=1)
# code lens, call hierarchy, override, macros
r, ms = req("textDocument/codeLens", {"textDocument": td})
print("code lens: %d in %.1f ms, e.g. %s" % (len(r), ms, [l["command"]["title"] for l in r if l.get("command")][:4]))
unresolved = [l for l in r if not l.get("command")]
if unresolved:
    rr, ms = req("codeLens/resolve", unresolved[0])
    print("code lens resolve (%.1f ms): %s" % (ms, rr["command"]["title"]))
fpos = pos_of("function ", 0, 0)
fpos = pos_of(text[text.index("function "):].split("(")[0].split()[-1])
r, ms = req("textDocument/prepareCallHierarchy", {"textDocument": td, "position": fpos})
print("call hierarchy item (%.1f ms): %s" % (ms, r and (r[0]["name"], r[0]["detail"])))
if r:
    rr, ms = req("callHierarchy/incomingCalls", {"item": r[0]})
    print("incoming calls (%.1f ms): %s" % (ms, [(c["from"]["name"], c["from"]["detail"], len(c["fromRanges"])) for c in rr][:5]))
    rr, ms = req("callHierarchy/outgoingCalls", {"item": r[0]})
    print("outgoing calls (%.1f ms): %s" % (ms, [(c["to"]["name"], c["to"]["detail"]) for c in rr][:6]))
cpos = {"line": text.count("\n", 0, text.index(";", text.index("class ")) ) + 1, "character": 0}
r, ms = req("unrealscript/overridable", {"textDocument": td, "position": cpos})
print("overridable (%.1f ms): %d, e.g. %s" % (ms, len(r), [(i["label"], i["description"]) for i in r[:4]]))
if r:
    pick = [i for i in r if i["label"].lower() == "postbeginplay"] or r
    rr, ms = req("unrealscript/override", {"textDocument": td, "position": cpos, "f": pick[0]["f"], "i": pick[0]["i"]})
    print("override %s (%.1f ms):\n%s" % (pick[0]["label"], ms, list(rr["changes"].values())[0][0]["newText"]))
k = text.find("`log(")
if k < 0: k = text.find("`")
if k >= 0:
    mp = {"line": text.count("\n", 0, k), "character": k - (text.rfind("\n", 0, k) + 1) + 2}
    r, ms = req("textDocument/hover", {"textDocument": td, "position": mp})
    print("macro hover (%.1f ms): %s" % (ms, r and r["contents"]["value"][:200]))
r, ms = req("textDocument/formatting", {"textDocument": td, "options": {"tabSize": 4, "insertSpaces": False}})
print("formatting (%.1f ms): %d line edits" % (ms, len(r)))
r, ms = req("textDocument/documentLink", {"textDocument": td})
print("document links (%.1f ms): %s" % (ms, [l["target"].split("/")[-1] for l in r][:5]))
r, ms = req("unrealscript/replication", {"uri": uri})
print("replication view (%.1f ms):\n%s" % (ms, "\n".join(r["markdown"].splitlines()[:14])))
# completion after a dot: insert "self." in a function body
k = text.index("{", text.index("function ")) + 1
edit = "\n\tself."
send({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"range": {"start": pos_of("{", 0, 0) if False else {"line": text.count("\n", 0, k), "character": k - (text.rfind("\n", 0, k) + 1)}, "end": {"line": text.count("\n", 0, k), "character": k - (text.rfind("\n", 0, k) + 1)}}, "text": edit}]}})
line = text.count("\n", 0, k) + 1
r, ms = req("textDocument/completion", {"textDocument": td, "position": {"line": line, "character": 6}})
print("completion after 'self.': %d items in %.1f ms, e.g. %s" % (len(r["items"]), ms, [i["label"] for i in r["items"][:8]]))
r, ms = req("textDocument/completion", {"textDocument": td, "position": {"line": line, "character": 1}})
print("completion at statement start: %d items in %.1f ms" % (len(r["items"]), ms))
time.sleep(3)
while not q.empty(): handle(q.get())
d = [n for n in notes if n[0] == "diag"]
print("diagnostics published for %d files, %d non-empty" % (len(d), len([x for x in d if x[2]])))
req("shutdown", None); send({"jsonrpc": "2.0", "method": "exit"})
