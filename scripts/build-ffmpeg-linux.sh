#!/usr/bin/env bash
# Builds the parts of FFmpeg that Riffle uses, as static libraries, so one
# program runs on every distribution. Usage: build-ffmpeg-linux.sh PREFIX
set -euo pipefail

prefix=$(realpath -m "${1:?usage: $0 PREFIX}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
jobs=$(nproc)
export PKG_CONFIG_PATH="$prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
mkdir -p "$prefix"

fetch() { git -c advice.detachedHead=false clone -q --depth 1 --branch "$2" "https://github.com/$1" "$work/$3"; }

fetch mirror/x264 stable x264
(cd "$work/x264" && ./configure --prefix="$prefix" --enable-static --enable-pic --disable-cli --disable-opencl >/dev/null && make -j"$jobs" >/dev/null && make install >/dev/null)

fetch xiph/opus v1.5.2 opus
cmake -S "$work/opus" -B "$work/opus/build" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" -DCMAKE_INSTALL_LIBDIR=lib \
    -DCMAKE_POSITION_INDEPENDENT_CODE=ON >/dev/null
cmake --build "$work/opus/build" -j"$jobs" --target install >/dev/null

fetch videolan/dav1d 1.5.1 dav1d
meson setup "$work/dav1d/build" "$work/dav1d" --prefix="$prefix" --libdir=lib --default-library=static --buildtype=release \
    -Denable_tools=false -Denable_tests=false >/dev/null
ninja -C "$work/dav1d/build" install >/dev/null

fetch FFmpeg/nv-codec-headers n13.0.19.0 nv
make -C "$work/nv" PREFIX="$prefix" install >/dev/null

fetch FFmpeg/FFmpeg n8.1 ffmpeg
cd "$work/ffmpeg"
./configure --prefix="$prefix" --pkg-config-flags=--static --enable-static --enable-pic --enable-gpl \
    --disable-autodetect --disable-programs --disable-doc --disable-network --disable-debug --disable-everything \
    --enable-libx264 --enable-libopus --enable-libdav1d \
    --enable-vaapi --enable-libdrm --enable-ffnvcodec --enable-nvenc --enable-nvdec --enable-cuda \
    --enable-libxcb --enable-libxcb-shm --enable-libxcb-xfixes --enable-libxcb-shape \
    --enable-encoder=libx264,libopus,h264_nvenc,hevc_nvenc,av1_nvenc,h264_vaapi,hevc_vaapi,av1_vaapi \
    --enable-decoder=h264,hevc,av1,libdav1d,opus,rawvideo \
    --enable-hwaccel=h264_vaapi,hevc_vaapi,av1_vaapi,h264_nvdec,hevc_nvdec,av1_nvdec \
    --enable-indev=xcbgrab --enable-filter=testsrc2,format,scale,null || { tail -40 ffbuild/config.log; exit 1; }
make -j"$jobs" >/dev/null
make install >/dev/null
echo "FFmpeg $(cat RELEASE 2>/dev/null) is in $prefix"
