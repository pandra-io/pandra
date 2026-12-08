# Reads .cargo/mutants.toml on stdin and prints, when its exclude_re list breaks the order the file's comment gives,
# what to move; it prints nothing for a list in order. The fences of the mutants and tidy quests run it.
#
# The entries under one comment form a group, the entries of a group stand in the order of their paths, and the groups
# in the order of their smallest paths, which are their first entries' once the entries are in order. A path is the
# entry's text from ^ to the first : with each \ escape undone, compared part by part between the /, as Rust's Path
# orders them. The groups are read from the lines, since TOML drops the comments: a comment after an entry on its line,
# or one with no entry below it, opens no group. The script exits with an error on a line it cannot read, or on lines
# that do not hold the entries TOML reads, so no layout of the list hides an entry. Of each list, the longest run
# already in order stays, and each other item is named, in the order of the moves, with the item it goes after or the
# top of its list.
import re
import sys
import tomllib

text = sys.stdin.read()
entries = tomllib.loads(text)["exclude_re"]
lines = text.splitlines()
start = lines.index("exclude_re = [") + 1
groups, comment = [], None
for number, line in enumerate(lines[start:], start + 1):
    line = line.strip()
    entry = re.fullmatch(r"'([^']*)'\s*,?\s*(#.*)?", line)
    if line == "]":
        break
    if line.startswith("#"):
        comment = comment or number
    elif entry:
        if comment or not groups:
            groups.append([comment or number, number, []])
        groups[-1][1] = number
        groups[-1][2].append((number, entry[1]))
        comment = None
    elif line:
        sys.exit(f"line {number} of .cargo/mutants.toml is neither an entry nor a comment of exclude_re")
else:
    sys.exit("no line ] ends exclude_re in .cargo/mutants.toml")
if [entry for group in groups for _, entry in group[2]] != entries:
    sys.exit("the lines of exclude_re in .cargo/mutants.toml do not hold the entries TOML reads")


def path(entry):
    found = re.match(r"\^([^:]*):", entry)
    if not found:
        sys.exit(f"the exclude_re entry {entry} has no path between ^ and a :")
    return re.sub(r"\\(.)", r"\1", found[1]).split("/")


def moves(keys, name, top):
    if keys == sorted(keys):
        return []
    chains = []
    for i, key in enumerate(keys):
        best = max((j for j in range(i) if keys[j] <= key), key=lambda j: chains[j][0], default=None)
        chains.append((1 if best is None else chains[best][0] + 1, best))
    kept, i = set(), max(range(len(keys)), key=lambda j: chains[j][0])
    while i is not None:
        kept.add(i)
        i = chains[i][1]
    order = sorted(range(len(keys)), key=keys.__getitem__)
    return [
        f"- {name(i)}: move it " + (f"after {name(order[place - 1])}" if place else f"to the top of {top}")
        for place, i in enumerate(order)
        if i not in kept
    ]


found = []
for group in groups:
    items = group[2]
    found += moves([path(entry) for _, entry in items], lambda i: f"the entry on line {items[i][0]} ({items[i][1]})", "its group")
keys = [min(path(entry) for _, entry in group[2]) for group in groups]
firsts = ["/".join(key) for key in keys]
found += moves(keys, lambda i: f"the group on lines {groups[i][0]}-{groups[i][1]} ({firsts[i]})", "exclude_re")
if found:
    print("The exclude_re entries of .cargo/mutants.toml stand in the order its comment gives; move each one below, in this order, a group with its comment:")
    print("\n".join(found))
