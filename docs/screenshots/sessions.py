# Writes the screenshots' pi session files: invented conversations, timed relative to now.
import json, sys, datetime, uuid, os
out = sys.argv[1]; work = sys.argv[2]
now = datetime.datetime.now(datetime.timezone.utc)
def ts(mins): return (now - datetime.timedelta(minutes=mins)).isoformat(timespec="milliseconds").replace("+00:00", "Z")
def usage(ctx, cost):
    return {"input": 12, "output": 900, "cacheRead": ctx, "cacheWrite": 2400, "totalTokens": ctx + 3312,
            "cost": {"input": 0.0, "output": 0.02, "cacheRead": cost, "cacheWrite": 0.01, "total": cost + 0.03}}
class S:
    def __init__(s, name, cwd):
        s.f = open(os.path.join(out, name + ".jsonl"), "w"); s.last = None
        s.put({"type": "session", "version": 3, "id": str(uuid.uuid4()), "timestamp": ts(60), "cwd": cwd})
    def put(s, e):
        if e.get("type") != "session":
            e["id"] = uuid.uuid4().hex[:8]; e["parentId"] = s.last; s.last = e["id"]
        s.f.write(json.dumps(e) + "\n")
    def user(s, mins, text):
        s.put({"type": "message", "timestamp": ts(mins), "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
    def asst(s, mins, content, ctx=180000, cost=0.4):
        s.put({"type": "message", "timestamp": ts(mins), "message": {"role": "assistant", "content": content,
               "provider": "anthropic", "model": "claude-opus-5-5", "usage": usage(ctx, cost)}})
    def tool(s, mins, name, args, result, ctx=180000):
        c = "c" + uuid.uuid4().hex[:6]
        s.asst(mins, [{"type": "toolCall", "id": c, "name": name, "arguments": args}], ctx)
        s.put({"type": "message", "timestamp": ts(mins), "message": {"role": "toolResult", "toolCallId": c, "toolName": name,
               "content": [{"type": "text", "text": result}], "isError": False}})
    def text(s, mins, t, ctx=180000):
        s.asst(mins, [{"type": "text", "text": t}], ctx)

p = S("parser", f"{work}/mobimux")
p.user(14, "The config parser panics on an empty file. Find out why, fix it, and add a test.")
p.asst(13, [{"type": "thinking", "thinking": "An empty file means no first line; look for an unchecked index."}])
p.tool(13, "read", {"path": "src/config.rs"}, "pub fn parse(text: &str) -> Result<Config> {\n    let header = text.lines().next().unwrap();\n    ...")
p.tool(12, "edit", {"path": "src/config.rs", "edits": [{"oldText": "    let header = text.lines().next().unwrap();", "newText": "    let Some(header) = text.lines().next() else {\n        return Ok(Config::default());\n    };"}]}, "Applied 1 edit.")
p.tool(11, "edit", {"path": "src/config.rs", "edits": [{"oldText": "mod tests {\n", "newText": "mod tests {\n    #[test]\n    fn an_empty_file_is_the_default() {\n        assert_eq!(parse(\"\").unwrap(), Config::default());\n    }\n\n"}]}, "Applied 1 edit.")
p.tool(10, "bash", {"command": "cargo test config"}, "running 6 tests\n......\ntest result: ok. 6 passed; 0 failed")
p.text(9, """Found it. `parse` took the first line with `unwrap()`, and an empty file has no first line.

**The fix:** an empty file now gives the default config, the same as a missing one.

| File | Before | Now |
|---|---|---|
| Empty | panic | default |
| Comments only | default | default |
| Missing | default | default |

All 6 config tests pass, including the new `an_empty_file_is_the_default`. Want me to check the other parsers for the same `unwrap()`?""", 310000)

t = S("tools", f"{work}/mobimux")
t.user(6, "Check the release notes against the changelog.")
t.text(5, "The release notes include every changelog entry; no corrections are needed.", 80000)

d = S("docs", f"{work}/docs")
d.user(3, "Regenerate the API reference and check every link.")
d.tool(2, "bash", {"command": "cargo doc --no-deps"}, "Finished `dev` profile in 41.2s", 95000)
d.asst(1, [{"type": "toolCall", "id": "cz1", "name": "bash", "arguments": {"command": "lychee --offline target/doc"}}], 98000)

g = S("garden", f"{work}/garden")
g.user(52, "Plan the vegetable beds for spring: what goes where, and when to sow.")
g.text(48, "Here is a plan for the three beds, sowing from March. Peas and broad beans go in first, along the north fence.", 60000)
