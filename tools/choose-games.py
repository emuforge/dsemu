#!/usr/bin/env python3
# Makes apps/dsemu-lab/games.tsv from what `dsemu-lab identify FOLDER` (or a parallel equivalent)
# prints for a No-Intro Nintendo DS set, applying dsemu's retail NTR curation rules:
# - Licensed retail Nintendo DS releases only (no demos, kiosks, promos, prototypes, betas,
#   unlicensed, aftermarket, pirate, Virtual Console, utilities, or DSi-exclusive carts).
# - Drop multi-game compilations / N-in-1 / Double Packs.
# - Keep only the latest revision and 1 release per unique title (preferring USA > World >
#   Europe > Australia > Canada > UK > Japan > other).
#
#   tools/choose-games.py nds.txt apps/dsemu-lab/games.tsv kept-names.txt
#
# A title's id and its releases never change once published: run this only for a new list, and
# add releases by hand afterwards.
import re
import sys
import unicodedata

HEADER = """\
# The releases that the lab runs (forge-sweep's games.rs has the format), for the Nintendo DS.
# What identifies a game is the lowercase SHA-1 of its complete `.nds` file (`dsemu-lab identify`).
# Retail licensed NTR / DSi-enhanced titles only (guides/rules.md): prototypes, betas, demos,
# samples, kiosks, promos, debug/test/utility carts, unlicensed/aftermarket/pirate games, Wii U
# Virtual Console re-releases, DSi-exclusive carts, multi-game packs, and bad dumps are excluded.
# One release per title (latest revision, preferring USA > World > Europe > Australia > Japan).
# Made from the owner's No-Intro files by tools/choose-games.py. It has no game data.
"""

# Tags (or comma-separated parts of tags) that exclude a file as non-retail.
OUT = re.compile(
    r"^(beta.*|proto.*|possible proto|prototype|demo.*|tech demo|sample|.*kiosk.*|debug.*|promo|unl"
    r"|pirate|aftermarket|homebrew|test program|not for resale|unknown|switch.*|limited run games"
    r"|evercade|retro-bit|piko interactive|qubyte classics|.*virtual console.*|.*collection.*"
    r"|.*switch online.*|classic mini.*|wii u.*|3ds.*|gamecube.*|club nintendo.*"
    r"|sdk .*|program|video.*|event.*|distribution.*|competition.*|tournament.*|download play.*"
    r"|ds download station.*|ndsmail|ds browser|dsiware.*|dsi exclusive|dsi-only"
    r"|\d{4}-\d\d-[\dx]{2}|(january|february|march|april|may|june|july|august|september|october"
    r"|november|december), \d{4})$",
    re.I,
)

# Titles that are non-game utilities, cheat devices, browsers, or distribution carts.
NOT_GAMES = re.compile(
    r"^(Action Replay\b|CodeBreaker\b|GameShark\b|Nintendo DS Browser\b|DS Download Station\b"
    r"|Nintendo DS.*Download Station|PictoChat\b|Aging\b|NTR.*Test\b|FlashMe\b"
    r"|Pokemon.*Distribution\b|.*Distribution\s*Cart|10th Anniversary\b|DS Vision\b"
    r"|Nintendo MP3 Player\b|Nintendo Zone\b|TV-?Tuner\b|DTV\b|Slide Adventure MAGKID.*Demo)",
    re.I,
)

# Multi-game compilations / N-in-1 / Double Packs.
MULTI_PACK = re.compile(
    r"(\b\d+\s*(?:games?\s*)?in\s*1\b|\bdouble\s*pack\b|\btriple\s*pack\b|\bcombo\s*pack\b"
    r"|\b\d+\s*game\s*pack\b|\b2\s*disney\s*games\b|\b2\s*pack\b|\bpack\s*\d+\s*en\s*1\b"
    r"|\b\d+\s*en\s*1\b|\b\d+\s*jeux\s*en\s*1\b|\b\d+\s*spiele\s*in\s*1\b|\bdual\s*pack\b"
    r"|\b2\s*in\s*1\b|\s\+\s)",
    re.I,
)

REGIONS = {
    "USA", "Europe", "Japan", "Germany", "France", "Australia", "Spain", "Italy", "Brazil",
    "Korea", "World", "Canada", "Netherlands", "Sweden", "UK", "United Kingdom", "China", "Asia",
    "Taiwan", "Hong Kong", "Scandinavia", "Denmark", "Norway", "Finland", "Russia", "Poland",
    "Greece", "Portugal", "Belgium",
}
LANGUAGES = re.compile(r"^([A-Z][a-z](-[A-Z]{2,3})?)([,+]([A-Z][a-z](-[A-Z]{2,3})?))*$")
REGION_PRIORITY = ["usa", "world", "europe", "australia", "canada", "united-kingdom", "uk", "japan"]
PRIMARY_REGIONS = set(REGION_PRIORITY)


def slug(s: str) -> str:
    s = unicodedata.normalize("NFKD", s).encode("ascii", "ignore").decode().replace("'", "")
    return re.sub(r"[^a-z0-9]+", "-", s.lower()).strip("-")


def fit(name: str, most: int = 120) -> str:
    if len(name) <= most:
        return name
    cuts = [name[: most + 1].rsplit(sep, 1)[0] for sep in (" + ", " - ") if sep in name[: most + 1]]
    if not cuts and " " in name[: most + 1]:
        cuts = [name[: most + 1].rsplit(" ", 1)[0]]
    return max(cuts, key=len).rstrip() if cuts else name[:most]


def display(t: str) -> str:
    parts = t.split(" - ")
    m = re.match(r"^(.*), (The|A|An|Les|La|Le|Die|Der|Das|El|Il)$", parts[0])
    if m:
        parts[0] = f"{m.group(2)} {m.group(1)}"
    return fit(" - ".join(parts))


def rev_num(tags: list[str]) -> float:
    for t in tags:
        m = re.match(r"^(?:Rev|v)\s*(\d+(?:\.\d+)?)", t.strip(), re.I)
        if m:
            try:
                return float(m.group(1))
            except ValueError:
                return 1.0
    return 0.0


def region_rank(region: str) -> int:
    parts = [slug(p.strip()) for p in region.split(",") if p.strip()]
    best = len(REGION_PRIORITY)
    for p in parts:
        if p in REGION_PRIORITY:
            best = min(best, REGION_PRIORITY.index(p))
    return best


def read(path: str):
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if not line:
                continue
            key, name = line.split("\t", 1)
            yield key, name


def main() -> None:
    if len(sys.argv) != 4:
        sys.exit("usage: choose-games.py IDENTIFIED.txt OUTPUT.tsv KEPT_NAMES.txt")

    candidates, left, seen_sha = [], [], {}
    for key, name in read(sys.argv[1]):
        stem = name[:-4] if name.lower().endswith((".zip", ".nds")) else name
        tags = re.findall(r"\(([^)]*)\)", stem)
        title = re.split(r" \(", stem, maxsplit=1)[0].strip()
        why = [t for t in tags if OUT.match(t) or any(OUT.match(p.strip()) for p in t.split(","))]
        if "[" in stem:
            why.append("bad dump")
        if NOT_GAMES.search(title):
            why.append("not a game")
        if MULTI_PACK.search(title):
            why.append("multi-game pack")
        if "[BIOS]" in stem.upper():
            why.append("bios")
        if why:
            left.append((name, why[0]))
            continue
        if key in seen_sha:
            left.append((name, "same data as " + seen_sha[key]))
            continue
        seen_sha[key] = name
        region = next((t for t in tags if all(r.strip() in REGIONS for r in t.split(","))), "")
        reg_parts = [slug(r.strip()) for r in region.split(",") if r.strip()]
        if not any(r in PRIMARY_REGIONS for r in reg_parts):
            left.append((name, f"localized region ({region or 'unknown'})"))
            continue
        disp = display(title)
        tid = slug(disp)
        if not tid:
            left.append((name, "empty slug"))
            continue
        candidates.append((key, tid, disp, region, tags, name))

    # Pick 1 release per unique title slug: best region priority, then highest Rev, then name.
    chosen_by_tid: dict[str, tuple] = {}
    for item in candidates:
        key, tid, disp, region, tags, name = item
        score = (region_rank(region), -rev_num(tags), name)
        if tid in chosen_by_tid:
            prev_score, prev_item = chosen_by_tid[tid]
            if score < prev_score:
                left.append((prev_item[5], f"superseded by {name}"))
                chosen_by_tid[tid] = (score, item)
            else:
                left.append((name, f"superseded by {prev_item[5]}"))
        else:
            chosen_by_tid[tid] = (score, item)

    rows = []
    for _, item in chosen_by_tid.values():
        key, tid, disp, region, tags, name = item
        extra = [t for t in tags if t != region and not LANGUAGES.match(t)]
        rel = "-".join(filter(None, [slug(region)] + [slug(t) for t in extra] + [key[:8]]))
        if len(rel) > 64:
            rel = "-".join(filter(None, [slug(region), key[:8]]))
        rows.append((key, tid, rel, disp, name))

    # Enforce forge-sweep limits: title id <= 64 chars, title_id + '/' + release < 90 chars.
    longest: dict[str, int] = {}
    for _, tid, rel, _, _ in rows:
        longest[tid] = max(longest.get(tid, 0), len(rel))
    short: dict[str, str] = {}
    used_short: set[str] = set()
    for tid, rel_len in sorted(longest.items()):
        max_len = min(64, 89 - 1 - rel_len)
        cut = tid if len(tid) <= max_len else tid[: max_len + 1].rsplit("-", 1)[0]
        if not cut:
            cut = tid[:max_len]
        if cut in used_short:
            idx = 2
            while f"{cut[: max_len - 3]}-{idx}" in used_short:
                idx += 1
            cut = f"{cut[: max_len - 3]}-{idx}"
        used_short.add(cut)
        short[tid] = cut

    rows = [(key, short[tid], rel, disp, name) for key, tid, rel, disp, name in rows]
    rows.sort(key=lambda r: (r[1], r[2]))

    with open(sys.argv[2], "w", encoding="utf-8") as f:
        f.write(HEADER)
        for key, tid, rel, disp, _ in rows:
            f.write(f"{key}\t{tid}\t{rel}\t{disp}\t\t\t\n")

    with open(sys.argv[3], "w", encoding="utf-8") as f:
        for _, _, rel, _, name in rows:
            f.write(f"nds\t{rel}\t{name}\n")
        for name, why in sorted(left):
            f.write(f"left out\t{why}\t{name}\n")

    print(f"kept {len(rows)} titles; left out {len(left)}")
    reasons: dict[str, int] = {}
    for _, why in left:
        if why.startswith("same data"):
            k = "same data"
        elif why.startswith("superseded by"):
            k = "regional/rev duplicate"
        elif why and why[0].isdigit():
            k = "dated"
        else:
            k = why.lower()
        reasons[k] = reasons.get(k, 0) + 1
    print("left out by reason:", sorted(reasons.items(), key=lambda x: -x[1])[:20])


if __name__ == "__main__":
    main()
