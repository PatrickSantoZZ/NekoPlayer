"""ocmp.py <google.txt> <nyan.txt> <out prefix>: compares oracle outputs, groups
mismatches by mnemonic (llvm-objdump), writes <prefix>.txt and <prefix>.bin."""
import collections, struct, subprocess, sys, os

LLVM = r"C:\Program Files\LLVM\bin"

def load(p):
    d = {}
    for line in open(p):
        f = line.split()
        if len(f) >= 3:
            d[int(f[0], 16)] = (int(f[1], 16) if f[1] != "DIED" else None, f[2])
        elif len(f) == 2 and f[1] == "DIED":
            d[int(f[0], 16)] = (None, "DIED")
    return d

g, n = load(sys.argv[1]), load(sys.argv[2])
prefix = sys.argv[3]
words = {}
gdied = ndied = 0
for i, (w, h) in g.items():
    if h == "DIED":
        gdied += 1
        continue
    if i not in n:
        continue
    nh = n[i][1]
    if nh == "DIED":
        ndied += 1
    if nh != h:
        words[i] = (w, nh == "DIED")

# Disassemble mismatching words.
order = sorted(words)
raw = b"".join(struct.pack("<I", words[i][0]) for i in order)
open(prefix + ".bin", "wb").write(raw)
obj = prefix + ".o"
subprocess.run([os.path.join(LLVM, "llvm-objcopy"), "-I", "binary", "-O", "elf64-littleaarch64",
                "--rename-section", ".data=.text,code", prefix + ".bin", obj], check=True)
dis = subprocess.run([os.path.join(LLVM, "llvm-objdump"), "-d", "--no-show-raw-insn", obj],
                     capture_output=True, text=True).stdout
text = {}
for line in dis.splitlines():
    if ":" in line and line.strip().split(":")[0].strip().isalnum():
        a, _, rest = line.partition(":")
        try:
            text[int(a.strip(), 16) // 4] = rest.strip()
        except ValueError:
            pass
groups = collections.defaultdict(list)
for k, i in enumerate(order):
    t = text.get(k, "?")
    groups[t.split()[0] if t != "?" else "?"].append((i, words[i][0], t, words[i][1]))
with open(prefix + ".txt", "w") as f:
    f.write(f"compared {len(g)} words; google died {gdied}, nyan died {ndied} (google ok); mismatches {len(words)}\n")
    for m, l in sorted(groups.items(), key=lambda x: -len(x[1])):
        f.write(f"\n{m}: {len(l)}\n")
        for i, w, t, died in l[:12]:
            f.write(f"  {i:06x} {w:08x} {t}{'  DIED' if died else ''}\n")
print(open(prefix + ".txt").read()[:6000])
