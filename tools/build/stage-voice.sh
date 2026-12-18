#!/bin/sh
# Stage the optional offline recognizer in a firmware root, without network access.
set -eu
if [ "$#" -ne 3 ]; then
    echo "Usage: sh tools/build/stage-voice.sh INCLUDE_DIR SPEECH_ASSETS IMAGE_ROOT" >&2
    exit 2
fi
repo=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
include=$1
assets=$2
root=${3:?An image root is required}
case ${Y2_MIC_DIAGNOSTIC:-0} in
    0|1) diagnostics=${Y2_MIC_DIAGNOSTIC:-0} ;;
    *) echo "Y2_MIC_DIAGNOSTIC must be 0 or 1" >&2; exit 2 ;;
esac
files="encoder_model.ort decoder_model_merged.ort tokens.txt libonnxruntime.so
libsherpa-onnx-c-api.so LICENSE LICENSE-onnx LICENSE-sherpa ThirdPartyNotices.txt"
for file in $files; do
    if [ ! -s "$assets/$file" ]; then
        echo "Missing speech asset $file" >&2
        exit 1
    fi
done
out="$root/usr/lib/y2-speech"
install -d -m 0755 "$out"
"${VOICE_CC:-arm-linux-gnueabihf-gcc}" -Wall -Wextra -Werror -O2 -I"$include" \
    -DY2_MIC_DIAGNOSTIC="$diagnostics" "$repo/tools/dev/mic-transcribe.c" \
    -L"$assets" -Wl,--allow-shlib-undefined -Wl,-rpath,'$ORIGIN' \
    -lsherpa-onnx-c-api -o "$out/transcribe"
chmod 0755 "$out/transcribe"
for file in $files; do
    install -m 0644 "$assets/$file" "$out/$file"
done
install -m 0644 "$repo/tools/dev/mic-cpu.conf" "$out/cpu.conf"
