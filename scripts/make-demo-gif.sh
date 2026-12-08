#!/usr/bin/env bash
# Stitch the frames captured by web/e2e/demo.spec.ts side by side into docs/img/demo.gif.
set -euo pipefail
cd "$(dirname "$0")/../docs/img/demo-raw"
fa=$(cat a.fps); fb=$(cat b.fps)
ffmpeg -loglevel error -y -framerate "$fa" -i a_%04d.jpg -framerate "$fb" -i b_%04d.jpg -filter_complex \
  "[0:v]fps=10,pad=iw+6:ih:0:0:color=#1f2933[l];[1:v]fps=10[r];[l][r]hstack=inputs=2,scale=1100:-1:flags=lanczos,split[s0][s1];[s0]palettegen=max_colors=96[p];[s1][p]paletteuse=dither=bayer:bayer_scale=4" \
  ../demo.gif
cd .. && rm -rf demo-raw && ls -l demo.gif
