#!/bin/sh
# Tests for packaging/homebrew/render. Run: sh packaging/homebrew/render.test.sh
set -eu
unset CDPATH

here=$(cd -- "$(dirname -- "$0")" && pwd)
render=$here/render
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fails=0
pass() { printf '  PASS [%s]\n' "$1"; }
fail() { printf '  FAIL [%s] %s\n' "$1" "$2"; fails=$((fails + 1)); }
sum() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

make_dist() { # <dir> <version>
  mkdir -p "$1"
  : >"$1/SHA256SUMS"
  for triple in aarch64-apple-darwin; do
    name=mesh-$2-$triple.tar.gz
    mkdir -p "$1/stage"
    printf '%s\n' "$triple" >"$1/stage/mesh"
    touch "$1/stage/README.md" "$1/stage/meshed" "$1/stage/meshed-daemon" "$1/stage/mesh-identity"
    tar -czf "$1/$name" -C "$1/stage" mesh meshed "${3:-meshed-daemon}" "${4:-mesh-identity}"
    printf '%s  %s\n' "$(sum "$1/$name")" "$name" >>"$1/SHA256SUMS"
  done
}

# A stable release renders one formula with one verified pin.
make_dist "$scratch/ok" 1.2.3
if sh "$render" "$scratch/ok" "$scratch/out" 2>"$scratch/err"; then pass render-ok; else fail render-ok "$(cat "$scratch/err")"; fi
formula=$scratch/out/Formula/mesh.rb
if [ "$(find "$scratch/out" -type f | wc -l)" -eq 1 ] && [ -f "$formula" ]; then pass only-formula; else fail only-formula "$(find "$scratch/out" -type f)"; fi
if [ "$(grep -c 'releases/download/v1.2.3/mesh-1.2.3-' "$formula")" -eq 1 ]; then pass one-url; else fail one-url "url count"; fi
if grep -q '^  depends_on :macos$' "$formula" && ! grep -q 'linux' "$formula"; then pass macos-only; else fail macos-only "formula must require macOS and name no Linux archive"; fi
ok=1
for triple in aarch64-apple-darwin; do
  expected=$(sum "$scratch/ok/mesh-1.2.3-$triple.tar.gz")
  grep -A1 "mesh-1.2.3-$triple.tar.gz\"" "$formula" | grep -q "sha256 \"$expected\"" || ok=0
done
if [ "$ok" -eq 1 ]; then pass pins-match; else fail pins-match "a sha256 is not the archive's"; fi
if sed -n '/^  on_macos do$/,/^  end$/p' "$formula" | grep -q '^    depends_on arch: :arm64$' &&
   ! grep -q 'x86_64-apple-darwin' "$formula" &&
   [ "$(grep -c 'depends_on arch:' "$formula")" -eq 1 ]; then
  pass apple-silicon-only
else
  fail apple-silicon-only "expected an arm64 requirement only on macOS"
fi
if grep -q 'homepage "https://github.com/LennardZuendorf/mesh"' "$formula"; then pass homepage; else fail homepage "wrong homepage"; fi
if grep -q 'bin.install "mesh"' "$formula" && grep -q '/mesh --version' "$formula"; then pass installs-mesh; else fail installs-mesh "missing mesh or version test"; fi
if grep -q 'bin.install "meshed"' "$formula"; then pass installs-meshed; else fail installs-meshed "no bin.install"; fi
if grep -q 'bin.install "meshed-daemon"' "$formula" && grep -q '/meshed-daemon --version' "$formula"; then pass installs-daemon; else fail installs-daemon "missing daemon or version test"; fi
if grep -q 'bin.install "mesh-identity"' "$formula" && grep -q '/mesh-identity --version' "$formula"; then pass installs-identity; else fail installs-identity "missing helper or version test"; fi
if grep -q '^  license "Apache-2.0"$' "$formula"; then pass license; else fail license "no Apache-2.0 license line"; fi
if grep -q -- '--check' "$formula" && grep -q -- '--version' "$formula"; then pass safe-test; else fail safe-test "test must use --version and --check"; fi
# brew style exempts URLs from Layout/LineLength; every other line must fit.
if awk '!/^ *url "/ && length > 118 { bad = 1 } END { exit bad }' "$formula"; then pass line-length; else fail line-length "a non-url line exceeds 118 characters"; fi
if command -v ruby >/dev/null 2>&1; then
  if ruby -c "$formula" >/dev/null 2>&1; then pass ruby-syntax; else fail ruby-syntax "$(ruby -c "$formula" 2>&1)"; fi
fi
if command -v brew >/dev/null 2>&1; then
  if HOMEBREW_NO_AUTO_UPDATE=1 brew style "$formula"; then
    pass brew-style
  else
    fail brew-style "Homebrew rejected the rendered formula"
  fi
fi

refuses() { # <name> <dist-dir> <expected message>
  if sh "$render" "$2" "$scratch/out-$1" >/dev/null 2>"$scratch/err-$1"; then
    fail "$1" "rendered"
  elif grep -q "$3" "$scratch/err-$1" && [ ! -f "$scratch/out-$1/Formula/mesh.rb" ]; then
    pass "$1"
  else
    fail "$1" "$(cat "$scratch/err-$1")"
  fi
}

make_dist "$scratch/old" 1.2.3 README.md
refuses missing-daemon "$scratch/old" 'missing meshed-daemon'

make_dist "$scratch/old-helper" 1.2.3 meshed-daemon README.md
refuses missing-helper "$scratch/old-helper" 'missing mesh-identity'

for triple in aarch64-apple-darwin; do
  bad=$scratch/bad-hash-$triple
  cp -R "$scratch/ok" "$bad"
  printf 'changed\n' >"$bad/mesh-1.2.3-$triple.tar.gz"
  refuses "bad-hash-$triple" "$bad" 'checksum mismatch'
done

make_dist "$scratch/missing" 1.2.3
rm "$scratch/missing/mesh-1.2.3-aarch64-apple-darwin.tar.gz"
refuses missing-archive "$scratch/missing" 'missing'

make_dist "$scratch/pre" 1.2.3-rc.1
refuses prerelease "$scratch/pre" 'stable'

make_dist "$scratch/two" 1.2.3
make_dist "$scratch/two-b" 1.2.4
cat "$scratch/two-b/SHA256SUMS" >>"$scratch/two/SHA256SUMS"
cp "$scratch/two-b"/*.tar.gz "$scratch/two/"
refuses two-versions "$scratch/two" 'exactly one'

make_dist "$scratch/linux" 1.2.3
printf '%s  mesh-1.2.3-x86_64-unknown-linux-musl.tar.gz\n' "$(sum "$scratch/linux/mesh-1.2.3-aarch64-apple-darwin.tar.gz")" >>"$scratch/linux/SHA256SUMS"
refuses linux-archive "$scratch/linux" 'exactly one'

make_dist "$scratch/extra" 1.2.3
printf '%s  mesh-1.2.3-x86_64-apple-darwin.tar.gz\n' "$(sum "$scratch/extra/mesh-1.2.3-aarch64-apple-darwin.tar.gz")" >>"$scratch/extra/SHA256SUMS"
refuses intel-mac-archive "$scratch/extra" 'exactly one'

mkdir -p "$scratch/nosums"
refuses no-sums "$scratch/nosums" 'missing'

if [ "$fails" -eq 0 ]; then echo 'render: all checks passed'; else echo "render: $fails check(s) failed"; exit 1; fi
