#!/usr/bin/with-contenv bash
# shellcheck shell=bash
# Re-apply the LazyLibrarian libgen (Library Genesis) direct-provider fixes on
# every container start, AFTER 99-ll-source-update.sh has pinned the app source.
#
# Why this exists: the pinned upstream LazyLibrarian (commit 6329e8c3) still
# mishandles the libgen.la/.li "tablelibgen" (edition.php) layout. Four fixes
# against directparser.py:
#   1. Title read from td[0].text = series junk -> pull it from the edition.php
#      anchor so results survive the fuzzy title match.
#   2. Over-specified search terms (subtitle + leading series index) return 0
#      rows -> strip bookSub and a leading "N.N " series index.
#   3. Anti-hotlink: ads.php returns empty without a same-host Referer -> send
#      one on the ads fetch (upstream already sends one on the file download).
#   4. Upstream skips non-get.php anchors on the ads page only for libgen.li ->
#      apply that to every libgen.* mirror.
#   5. The file download's timeout=90 is a cap on the whole transfer when not
#      streaming, and the libgen CDN serves ~30 KB/s, so files over ~2.5 MB
#      never finish -> stream it, which makes 90s a stall timeout instead.
#
# Runs as root via linuxserver's /custom-cont-init.d, in ascending filename
# order. NOTE: the collation ignores the hyphen, so a "99b-" name would sort
# BEFORE "99-ll-source-update.sh" (b < l) and get its patches wiped by the
# source pin. A letter prefix ("zz-") sorts after any "99-" script, so this
# always runs AFTER the source is pinned. Idempotent and fail-safe: on any
# error it leaves the source as-is, records the reason in
# /config/.ll-libgen-patch-failed (removed on success) for health checks, and
# never blocks container start.
set -uo pipefail

APP="/app/lazylibrarian/lazylibrarian"
FAILED_MARKER="/config/.ll-libgen-patch-failed"
log() { echo "[ll-libgen-patch] $*"; }

[[ -f "${APP}/directparser.py" ]] || { log "directparser.py missing, skipping"; exit 0; }

if ! result="$(python3 - "$APP" 2>&1 <<'PYEOF'
import io, sys
APP = sys.argv[1]
DP = f"{APP}/directparser.py"

def edit(path, pairs, guard):
    s = io.open(path, encoding="utf-8").read()
    if guard in s:
        return "present"
    for old, new in pairs:
        if old not in s:
            raise RuntimeError(f"anchor not found in {path}: {old[:60]!r}")
        s = s.replace(old, new, 1)
    compile(s, path, "exec")
    io.open(path, "w", encoding="utf-8").write(s)
    return "applied"

# ---- directparser.py ----
dp_pairs = [
  # (1) title from edition.php anchor
  ("                            title = td[0].text.split('\\n')[0].strip()\n",
   "                            title = ''\n"
   "                            _t0 = BeautifulSoup(str(td[0]), 'html5lib')\n"
   "                            for _a in _t0.find_all('a'):\n"
   "                                if 'edition.php' in (_a.get('href') or ''):\n"
   "                                    _txt = _a.text.strip()\n"
   "                                    if _txt and not _txt.replace('-', '').replace(' ', '').isdigit():\n"
   "                                        title = _txt\n"
   "                                        break\n"
   "                            if not title:\n"
   "                                title = td[0].text.split('\\n')[0].strip()\n"),
  # (2) clean search term: strip leading series index + bookSub
  ("    sterm = make_unicode(book['searchterm'])\n",
   "    sterm = make_unicode(book['searchterm'])\n"
   "    _p = sterm.split(' ', 1)\n"
   "    if len(_p) > 1 and _p[0].replace('.', '', 1).isdigit():\n"
   "        sterm = _p[1]\n"
   "    _sub = make_unicode(book.get('bookSub', '') or '')\n"
   "    if _sub:\n"
   "        _subn = ' '.join(''.join(c if (c.isalnum() or c.isspace()) else ' ' for c in _sub).split()).lower()\n"
   "        _stn = ' '.join(sterm.split())\n"
   "        if _subn and _subn in _stn.lower():\n"
   "            sterm = _stn[:_stn.lower().find(_subn)].strip()\n"
   "    sterm = sterm.split(':')[0].strip()\n"
   "    if sterm and sterm != book['searchterm']:\n"
   "        book = dict(book)\n"
   "        book['searchterm'] = sterm\n"),
  # (3) same-host referer on the ads redirect fetch
  ("                            bookresult, success = fetch_url(url, impersonate='chrome')\n",
   "                            bookresult, success = fetch_url(url, impersonate='chrome', headers={"
   "'Referer': ('{}://{}/'.format(urlparse(url).scheme, urlparse(url).netloc) if url.startswith('http') else host + '/')})\n"),
  # (4) skip non-get.php anchors on every libgen mirror, not just libgen.li
  ("if 'get.php' not in output and nhost.netloc == 'libgen.li':\n",
   "if 'get.php' not in output and nhost.netloc.startswith('libgen.'):\n"),
  # (5) stream the download so the timeout only fires on a stalled transfer
  ("        response = sess.get(url, headers=headers, timeout=90,\n",
   "        response = sess.get(url, headers=headers, timeout=90, stream=True,\n"),
  ("        response = sess.get(url, headers=headers, timeout=90, verify=False)\n",
   "        response = sess.get(url, headers=headers, timeout=90, verify=False, stream=True)\n"
   "    response.content = b''.join(response.iter_content())\n"),
]
try:
    print(edit(DP, dp_pairs, guard="'Referer': ('{}://{}/'.format(urlparse(url)"))
except Exception as e:
    print(f"directparser: {e}"); sys.exit(1)
PYEOF
)"; then
    echo "${result}" > "${FAILED_MARKER}"
    log "patch error, leaving source unpatched (reason in ${FAILED_MARKER}): ${result}"
    exit 0
fi

rm -f "${FAILED_MARKER}"
log "libgen patches ${result}"
