# The environment build.sh builds ESP-IDF's bootloader in: a file system where Espressif's
# prebuilt RISC-V toolchain runs. Only for that build, not part of the dev shell.
{ pkgs }:
pkgs.buildFHSEnv {
  name = "esp-idf-fhs";
  targetPkgs =
    p: with p; [
      cacert
      ccache
      cmake
      file
      git
      gnumake
      libusb1
      ninja
      python3
      stdenv.cc.cc.lib
      systemdLibs
      which
      zlib
    ];
  runScript = "bash";
}
