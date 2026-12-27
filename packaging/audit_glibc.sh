#!/usr/bin/env bash
# KylinCleaner CI 门禁：审计产物最高 GLIBC 符号版本 ≤ 基线，且无 webkit2gtk-4.1 / libsoup-3.0 依赖
# 用法: audit_glibc.sh <binary_or_dir> [baseline=2.28]
set -euo pipefail

TARGET="${1:?用法: audit_glibc.sh <二进制或目录> [基线版本]}"
BASELINE="${2:-2.28}"
FAIL=0

ver_to_int() {
  awk -F. '{printf "%d", ($1*10000 + $2*100 + ($3+0))}' <<< "$1"
}
BASE_INT=$(ver_to_int "$BASELINE")

check_bin() {
  local bin="$1"
  local max_ver="" max_int=0 v v_int
  while IFS= read -r v; do
    [ -z "$v" ] && continue
    v_int=$(ver_to_int "$v")
    if (( v_int > max_int )); then max_int=$v_int; max_ver=$v; fi
  done < <(objdump -T "$bin" 2>/dev/null | grep -oE 'GLIBC_[0-9]+\.[0-9]+' | sed 's/GLIBC_//' | sort -u)

  printf '  %-48s 最高 GLIBC: %s (基线 %s)\n' "$(basename "$bin")" "${max_ver:-无}" "$BASELINE"
  if (( max_int > BASE_INT )); then
    echo "    ✗ 超出基线！" >&2
    FAIL=1
  fi
  if ldd "$bin" 2>/dev/null | grep -qE 'webkit2gtk-4\.1|libsoup-3\.0|not found'; then
    echo "    ✗ 存在不兼容依赖或缺失库！" >&2
    ldd "$bin" | grep -E 'webkit2gtk-4\.1|libsoup-3\.0|not found' >&2 || true
    FAIL=1
  fi
}

echo "=== KylinCleaner ELF 符号门禁（基线 glibc ${BASELINE}）==="
if [ -d "$TARGET" ]; then
  while IFS= read -r -d '' f; do check_bin "$f"; done < <(find "$TARGET" -type f -executable -print0)
else
  check_bin "$TARGET"
fi

if (( FAIL )); then
  echo "门禁结果：FAIL（需在 glibc ${BASELINE} 构建容器内重新编译）"
  exit 1
fi
echo "门禁结果：PASS"
