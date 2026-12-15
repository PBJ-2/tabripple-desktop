#!/bin/bash
# iOS 앱 아이콘(1024px, 모서리가 각진 정사각형)으로 macOS 앱 아이콘 `AppIcon.icns`를 만든다.
# macOS 아이콘은 가장자리 여백(824px 틀 안)에 둥근 사각형 모양과 옅은 그림자가 있어야 Dock에서 다른 앱과 크기·모양이 맞는다.
# 결과 `AppIcon.icns`는 저장소에 넣어 두고 build.sh가 번들에 복사한다. 아이콘을 바꿨을 때만 이 스크립트를 다시 돌린다(python3 + Pillow 필요).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
# usage: make-icon.sh <path to a 1024px square AppIcon.png>
SRC="${1:?usage: make-icon.sh <path to a 1024px square AppIcon.png>}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
SET="$WORK/AppIcon.iconset"
mkdir -p "$SET"

python3 - "$SRC" "$SET" <<'EOF'
import sys
from PIL import Image, ImageDraw, ImageFilter

src, out = sys.argv[1], sys.argv[2]
SIZE, BODY, RADIUS = 1024, 824, 185  # Apple 아이콘 격자: 1024 캔버스, 824 몸체, 모서리 반지름 약 185
art = Image.open(src).convert("RGBA").resize((BODY, BODY), Image.LANCZOS)

# 모서리는 4배로 그린 뒤 줄여 계단 없이 만든다
ss = 4
mask = Image.new("L", (BODY * ss, BODY * ss), 0)
ImageDraw.Draw(mask).rounded_rectangle((0, 0, BODY * ss - 1, BODY * ss - 1), RADIUS * ss, fill=255)
mask = mask.resize((BODY, BODY), Image.LANCZOS)

off = (SIZE - BODY) // 2
canvas = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
shadow = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
shadow.paste((0, 0, 0, 90), (off, off + 12), mask)
canvas = Image.alpha_composite(canvas, shadow.filter(ImageFilter.GaussianBlur(14)))
body = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
body.paste(art, (off, off), mask)
canvas = Image.alpha_composite(canvas, body)

for name, px in [("16x16", 16), ("16x16@2x", 32), ("32x32", 32), ("32x32@2x", 64), ("128x128", 128), ("128x128@2x", 256),
                 ("256x256", 256), ("256x256@2x", 512), ("512x512", 512), ("512x512@2x", 1024)]:
    canvas.resize((px, px), Image.LANCZOS).save(f"{out}/icon_{name}.png")
EOF

iconutil -c icns "$SET" -o "$HERE/AppIcon.icns"
echo "완료: $HERE/AppIcon.icns"
