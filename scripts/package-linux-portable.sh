#!/usr/bin/env bash
# 打 Linux 便携包:可执行文件 + 非 glibc 依赖库 + run.sh + 说明。
# 用法:scripts/package-linux-portable.sh <mu 可执行文件> [输出目录,默认 dist/linux-portable]
#
# 为什么只带"非 glibc"的库:glibc 必须用运行机器自带的那一套,带过去会直接崩;
# 其余 alsa / fontconfig / freetype / expat / png / brotli / uuid / z / gcc_s
# 这些在干净的发行版上未必有,带上才谈得上"解压即用"。
set -euo pipefail

BIN=${1:?用法: scripts/package-linux-portable.sh <可执行文件> [输出目录]}
OUT=${2:-dist/linux-portable}

if [ ! -f "$BIN" ]; then
  echo "找不到可执行文件:$BIN" >&2
  exit 1
fi

rm -rf "$OUT"
mkdir -p "$OUT/lib"
cp "$BIN" "$OUT/mu"
chmod +x "$OUT/mu"

copied=0
while read -r lib; do
  [ -z "$lib" ] && continue
  base=$(basename "$lib")
  case "$base" in
    libc.so*|libm.so*|libpthread.so*|libdl.so*|librt.so*|libresolv.so*|ld-linux*|linux-vdso*)
      continue ;;
  esac
  cp -L "$lib" "$OUT/lib/$base"
  copied=$((copied + 1))
done < <(ldd "$BIN" | awk '/=> \// {print $3}')

cat > "$OUT/run.sh" <<'EOF'
#!/bin/sh
# 用包内的库启动,避免依赖系统是否装了 alsa / fontconfig 等。
DIR=$(cd "$(dirname "$0")" && pwd)
LD_LIBRARY_PATH="$DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export LD_LIBRARY_PATH
exec "$DIR/mu" "$@"
EOF
chmod +x "$OUT/run.sh"

cat > "$OUT/README-linux.md" <<'EOF'
# mu · Linux 便携包

解压后直接运行:

```sh
./run.sh                 # 图形界面
./run.sh --cli --scan ~/Music --db ./mu.db   # 无头扫库
```

`lib/` 里是除 glibc 之外的依赖库(alsa / fontconfig / freetype / expat / png / brotli / uuid / z / gcc_s),
`run.sh` 会通过 `LD_LIBRARY_PATH` 优先使用它们,所以不需要在系统里安装这些开发包。

仍需系统自带的:glibc ≥ 2.35、X11 或 Wayland 图形会话、中文字体(推荐 Noto Sans CJK)。
APE / WMA / TAK / DSD 等格式另需 ffmpeg,可用 `MU_FFMPEG` 指定路径。
EOF

echo "打包完成:$OUT (可执行文件 + $copied 个依赖库)"