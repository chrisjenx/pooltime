import json,sys
for l in open(sys.argv[1]):
    e=json.loads(l)
    if e["dir"]=="in" and isinstance(e["msg"],dict) and e["msg"].get("method")=="server/discover":
        print("client extensions:", sorted(e["msg"]["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"].get("extensions",{}).keys())); break
ms=[e["msg"].get("method") for e in map(json.loads,open(sys.argv[1])) if e["dir"]=="in" and isinstance(e["msg"],dict)]
print("methods:", sorted(set(m for m in ms if m)))
