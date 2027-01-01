#!/bin/bash
# Build both standalone CLI tools from the same upstream tarball.
set -euo pipefail
export LC_ALL=C
here=$(cd "$(dirname "$0")" && pwd)
version=9.1
archive="ffmpeg-$version.tar.xz"
sha256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
jobs=${JOBS:-4}
work=${1:?Usage: bash build.sh BUILD_DIRECTORY [macos|windows|all]}
target=${2:-all}
case "$target" in
    macos|windows|all) ;;
    *) echo "Unknown target: $target" >&2; exit 2 ;;
esac
mkdir -p "$work"
cd "$work"
export TMPDIR="$PWD"
if [[ ! -f $archive ]]; then
    if [[ -f $here/$archive ]]; then
        cp "$here/$archive" .
    else
        curl --fail --location --proto '=https' --retry 3 \
            "https://ffmpeg.org/releases/$archive" -o "$archive.part"
        mv "$archive.part" "$archive"
    fi
fi
printf '%s  %s\n' "$sha256" "$archive" | shasum -a 256 -c -

# FFmpeg's Makefiles and configure probes require paths without spaces.
# Relative paths also avoid embedding the local build location in -version.
build=$(mktemp -d build.XXXXXXXX)
tar -xf "$archive" -C "$build"
src="ffmpeg-$version"
dist="$PWD/dist"
licenses="$dist/licenses/FFmpeg"
mkdir -p "$licenses"
cp "$archive" "$build/$src"/{COPYING.LGPLv2.1,LICENSE.md} \
    "$here"/{build.sh,README.md,COPYING.mingw-w64} "$licenses/"
cd "$build"

build_cli() (
    local platform=$1 suffix=$2
    shift 2
    mkdir "$platform"
    cd "$platform"
    mkdir tmp
    export TMPDIR=./tmp
    ln -s "../$src" src
    ./src/configure \
        --disable-autodetect --disable-network --disable-doc --disable-debug \
        --disable-shared --enable-static --disable-gpl --disable-version3 --disable-nonfree \
        --disable-ffplay --disable-avdevice --disable-everything \
        --enable-ffmpeg --enable-ffprobe --enable-protocol=file,pipe \
        --enable-demuxer=mov,flv --enable-muxer=mp4,null \
        --enable-decoder=h264,hevc,aac --enable-parser=h264,hevc,aac \
        --enable-encoder=wrapped_avframe,pcm_s16le --enable-bsf=aac_adtstoasc \
        --enable-filter=aresample,aformat,format,null,anull \
        --enable-cross-compile "$@"
    grep -F 'LGPL version 2.1 or later' config.h
    make -j"$jobs" "ffmpeg$suffix" "ffprobe$suffix"
)

# Each compiler runs in its own tree. Keep diagnostics separate.
pids=()
platforms=()
start_build() {
    echo "Building $1, see $build/$1.log"
    build_cli "$@" > "$1.log" 2>&1 &
    pids+=("$!")
    platforms+=("$1")
}

if [[ $target != macos ]]; then
    start_build windows-x64 .exe --target-os=mingw32 --arch=x86_64 \
        --cross-prefix=x86_64-w64-mingw32- --disable-x86asm \
        --disable-pthreads --enable-w32threads --disable-stripping --extra-ldflags='-s -static -Wl,--no-insert-timestamp'
fi

if [[ $target != windows ]]; then
    for arch in arm64 x86_64; do
        flags="-arch $arch -mmacosx-version-min=12.0"
        options=(--target-os=darwin --cc=clang --extra-cflags="$flags"
                 --enable-pthreads --extra-ldflags="$flags")
        if [[ $arch == arm64 ]]; then
            options+=(--arch=aarch64)
        else
            options+=(--arch=x86_64 --disable-x86asm)
        fi
        start_build "$arch" '' "${options[@]}"
    done
fi

failed=0
for i in "${!pids[@]}"; do
    platform=${platforms[$i]}
    if ! wait "${pids[$i]}"; then
        tail -n 30 "$platform.log" >&2
        failed=1
    elif [[ $platform == windows-x64 ]]; then
        mkdir -p "$dist/windows-x64"
        cp windows-x64/{ffmpeg,ffprobe}.exe "$dist/windows-x64/"
    fi
done
((failed == 0)) || exit 1

if [[ $target != windows ]]; then
    mkdir -p "$dist/macos-universal2"
    for tool in ffmpeg ffprobe; do
        binary="$dist/macos-universal2/$tool"
        lipo -create "arm64/$tool" "x86_64/$tool" -output "$binary"
        lipo "$binary" -verify_arch arm64 x86_64
        codesign --force --sign - --timestamp=none "$binary"
        codesign --verify --strict --all-architectures "$binary"
    done
fi
