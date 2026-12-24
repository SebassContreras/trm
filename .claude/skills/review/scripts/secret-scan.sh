#!/usr/bin/env bash
# Scan the ADDED lines of a unified diff for likely secrets. Values are masked.
# Usage: git diff HEAD | bash secret-scan.sh      (or: bash secret-scan.sh < change.diff)
# Exit code: 1 if anything was found, 0 otherwise. Heuristic: confirm each hit by reading the code.
set -u

awk '
function mask(s) { return (length(s) <= 6) ? "******" : substr(s, 1, 4) "******" }
function hit(kind, val) { printf "%s:%d [%s] %s\n", file, line, kind, mask(val); found = 1 }
function scan(t,   m) {
  if (match(t, /AKIA[0-9A-Z]{16}/))                       hit("aws-access-key", substr(t, RSTART, RLENGTH))
  if (match(t, /-----BEGIN [A-Z ]*PRIVATE KEY-----/))     hit("private-key", "-----BEGIN")
  if (match(t, /gh[pousr]_[A-Za-z0-9]{30,}/))             hit("github-token", substr(t, RSTART, RLENGTH))
  if (match(t, /github_pat_[A-Za-z0-9_]{30,}/))           hit("github-token", substr(t, RSTART, RLENGTH))
  if (match(t, /xox[abprs]-[A-Za-z0-9-]{10,}/))           hit("slack-token", substr(t, RSTART, RLENGTH))
  if (match(t, /sk-[A-Za-z0-9_-]{24,}/))                  hit("api-key", substr(t, RSTART, RLENGTH))
  if (match(t, /eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]+/)) hit("jwt", substr(t, RSTART, RLENGTH))
  if (match(t, /[a-z][a-z0-9+.-]*:\/\/[^\/ :@]+:[^\/ @]{3,}@/)) hit("credentials-in-url", substr(t, RSTART, RLENGTH))
  if (match(tolower(t), /(password|passwd|secret|token|api[_-]?key|private[_-]?key)[a-z0-9_]*["\x27]?[[:space:]]*[:=][[:space:]]*["\x27][^"\x27 ]{8,}["\x27]/))
                                                          hit("hardcoded-credential", substr(t, RSTART, RLENGTH))
}
/^\+\+\+ / {
  file = $2; sub(/^b\//, "", file)
  if (file ~ /(^|\/)\.env(\.[A-Za-z0-9_-]+)?$/ && file !~ /\.(example|sample|template)$/) {
    printf "%s:1 [env-file] file added or changed\n", file; found = 1
  }
  if (file ~ /\.(pem|key|p12|pfx)$/) { printf "%s:1 [key-file] file added or changed\n", file; found = 1 }
  next
}
/^@@ / { split($3, a, ","); line = substr(a[1], 2) + 0; next }
/^\+/  { scan(substr($0, 2)); line++; next }
/^ /   { line++; next }
END    { exit found ? 1 : 0 }
'
