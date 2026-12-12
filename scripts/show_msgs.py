"""Pretty-print myharness session messages JSON (smoke helper)."""
import json
import sys

for m in json.load(open(sys.argv[1], encoding="utf-8")):
    role = m["role"]
    txt = "".join(b.get("text", "") for b in m["blocks"] if b["type"] == "text")
    calls = [
        f'{b["call"]["name"]}{json.dumps(b["call"]["arguments"], ensure_ascii=False)[:80]}'
        for b in m["blocks"]
        if b["type"] == "tool_call"
    ]
    txt = txt.replace("\n", " ")
    if len(txt) > 110:
        txt = txt[:110] + "…"
    usage = m.get("usage")
    tail = f' [usage {usage["input_tokens"]}/{usage["output_tokens"]}]' if usage else ""
    print(f'{role:9}| {txt} {"| CALL: " + "; ".join(calls) if calls else ""}{tail}')
