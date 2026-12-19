# COSMIC Screen Recorder

A light screen recorder for the COSMIC desktop, built with [libcosmic](https://github.com/pop-os/libcosmic). Record your screen, a window or just an area of the screen with system sound and your microphone, see which display is being recorded and for how long from an icon in the panel, then trim it, add smooth zooms and a background, and export it as MP4 or GIF. Frame rate, quality, the mouse pointer and the file type can be changed in Preferences. Everything runs on the CPU.

![Screen Recorder](docs/demo.gif)

## Getting started

Tested on Pop!_OS 24.04 with COSMIC.

1. Install the build tools, the recording tools and Rust:

   ```bash
   sudo apt install build-essential pkg-config cmake libexpat1-dev libfontconfig-dev libfreetype-dev libxkbcommon-dev libwayland-dev ffmpeg gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-pipewire
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   ```

2. Clone, build and install:

   ```bash
   git clone https://github.com/urdadx/cosmic-screen-recorder.git
   cd cosmic-screen-recorder
   cargo build --release
   ./install.sh
   ```

Then open **Screen Recorder** from the launcher.
