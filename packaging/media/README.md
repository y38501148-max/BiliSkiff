# FFmpeg 9.1

本发行包附带 FFmpeg 项目提供的命令行程序 ffmpeg 和 ffprobe。应用以独立进程调用这两个程序。FFmpeg 的库静态链接在这两个程序内。

FFmpeg 的版权归 FFmpeg 开发者和各源文件列出的贡献者所有。本构建采用 GNU Lesser General Public License 2.1 或更高版本，按原样提供，不附带任何担保。许可全文见 COPYING.LGPLv2.1，上游组件许可说明见 LICENSE.md。Windows 版本所用的 MinGW-w64 工具链许可声明见 COPYING.mingw-w64。

本目录的 ffmpeg-9.1.tar.xz 是构建所用的完整上游源码包，未修改源码。项目地址为 https://ffmpeg.org/ ，源码下载地址为 https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz 。build.sh 记录了源码的 SHA-256 和完整编译参数。可以按许可证条款修改、重新编译和再分发 FFmpeg。

## 构建

在 macOS 上安装 Xcode Command Line Tools。编译 Windows 版本还需要 MinGW-w64 的 x86_64-w64-mingw32 工具链。发行包使用 Apple Clang 17 和 MinGW-w64 14.0.0（GCC 15.2.0）。

在包含 build.sh 的目录运行以下命令。选择一个可写的工作目录存放临时文件和输出。脚本优先读取工作目录或脚本目录中的源码包，找不到时才从上游下载。校验不通过时脚本会退出。

```sh
bash build.sh "$PWD/build" all
```

将 all 改为 macos 或 windows 可单独构建一个平台。macOS 12 及以上版本使用 dist/macos-universal2 中的通用程序，包含 arm64 和 x86_64 两种架构。Windows x64 程序位于 dist/windows-x64。dist/licenses/FFmpeg 包含随包分发的源码、构建脚本和许可文件。

## 功能范围

此构建仅启用本地文件和管道协议，支持读取 MOV、MP4、分片 MP4 和 FLV，复制音视频流生成 MP4，并解码 H.264、HEVC 和 AAC 以检查文件完整性。未启用网络、GPL、nonfree 或 AV1 解码器。运行 ffmpeg -version 可查看当前架构的构建参数，运行 ffmpeg -L 可查看许可声明。
