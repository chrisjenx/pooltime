import sys, os
sys.path.insert(0, os.path.dirname(__file__))
from term import *
src, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
for f in sorted(os.listdir(src)):
    if not f.endswith(".html") or (len(sys.argv) > 3 and sys.argv[3] not in f):
        continue
    cols, rows = map(int, f.split("_")[0].split("x"))
    w, h = term_size(cols, rows)
    shot(page(term(read_cells(os.path.join(src, f)))), os.path.join(out, f[:-5] + ".png"), int(w + 56), int(h + 48))
    print(f)
