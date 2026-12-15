#!/usr/bin/env bash
# 生成演示曲库:3 首带完整标签的 mp3 + 1 首 flac + 1 个 m3u 列表。
# 仅用于本地验证"扫描 → 索引 → 播放"链路,音源是 ffmpeg 合成的正弦波。
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p samples/夜航星

gen() { # 文件名 标题 艺人 专辑 音轨 频率 时长
  local out="$1" title="$2" artist="$3" album="$4" no="$5" freq="$6" dur="$7"
  ffmpeg -v error -y -f lavfi -i "sine=frequency=${freq}:duration=${dur}" \
    -metadata title="$title" -metadata artist="$artist" -metadata album="$album" \
    -metadata track="$no" -metadata date=2021 -metadata genre=Electronic \
    -codec:a libmp3lame -b:a 128k "$out"
}

gen "samples/夜航星/01 夜航星.mp3" "夜航星" "不才" "夜航星" 1 440 12
gen "samples/夜航星/02 星间叙事.mp3" "星间叙事" "不才" "夜航星" 2 523 9
gen "samples/夜航星/03 归途.mp3" "归途" "灰澈" "夜航星" 3 349 7

ffmpeg -v error -y -f lavfi -i "sine=frequency=392:duration=6" \
  -metadata title="旧磁带" -metadata artist="灰澈" -metadata album="单曲" \
  -metadata track=1 "samples/旧磁带.flac"

# WMA:symphonia 解不了,用来验证 ffmpeg 外部解码路径
ffmpeg -v error -y -f lavfi -i "sine=frequency=294:duration=8" \
  -metadata title="试音曲" -metadata artist="灰澈" -metadata album="格式测试" \
  -codec:a wmav2 -b:a 96k "samples/试音曲.wma"

# 在线取词的活靶子:元信息是真的(LRCLib 收录 Coldplay《Yellow》),音频仍是合成音。
ffmpeg -v error -y -f lavfi -i "sine=frequency=330:duration=260" \
  -metadata title="Yellow" -metadata artist="Coldplay" -metadata album="Parachutes" \
  -metadata track=1 -ac 1 -codec:a libmp3lame -b:a 32k "samples/Coldplay - Yellow.mp3"

# 手写一首同步歌词(.lrc),验证"本地歌词源优先于网络源"。
cat > "samples/夜航星/01 夜航星.lrc" <<'EOF'
[ti:夜航星]
[ar:不才]
[00:00.50]夜航星 · 演示歌词
[00:02.60]舷窗外是没有岸的海
[00:05.10]我把坐标写进风里
[00:07.60]让它替我发一次电波
[00:10.10]听见的人请回一句
[00:11.60]我还在航行
EOF

cat > samples/夜航星/夜航星.m3u8 <<'EOF'
#EXTM3U
#EXTINF:12,不才 - 夜航星
01 夜航星.mp3
#EXTINF:9,不才 - 星间叙事
02 星间叙事.mp3
#EXTINF:7,灰澈 - 归途
03 归途.mp3
EOF

# 封面演示:一个目录封面(夜航星),一个内嵌封面(Yellow)。
convert -size 480x480 gradient:'#1b1e3a-#4a3aa8' -gravity center \
  -font DejaVu-Sans -pointsize 40 -fill '#d9d5ff' -annotate 0 'YE HANG XING' \
  "samples/夜航星/cover.jpg" 2>/dev/null || \
  convert -size 480x480 gradient:'#1b1e3a-#4a3aa8' "samples/夜航星/cover.jpg"

convert -size 480x480 gradient:'#3a2a00-#e0b23c' -gravity center \
  -font DejaVu-Sans -pointsize 44 -fill '#241a00' -annotate 0 'YELLOW' \
  /tmp/yellow-cover.jpg 2>/dev/null || \
  convert -size 480x480 gradient:'#3a2a00-#e0b23c' /tmp/yellow-cover.jpg

ffmpeg -v error -y -i "samples/Coldplay - Yellow.mp3" -i /tmp/yellow-cover.jpg \
  -map 0:a -map 1:v -c:a copy -c:v mjpeg -id3v2_version 3 \
  -metadata:s:v title="Album cover" -metadata:s:v comment="Cover (front)" \
  /tmp/yellow-tagged.mp3
mv -f /tmp/yellow-tagged.mp3 "samples/Coldplay - Yellow.mp3"

echo "已生成:"
find samples -type f | sort