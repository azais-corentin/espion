# bootloader

The second-stage bootloader of `cam-p4`: ESP-IDF's, with **rollback** on. Without it a bad update
would be started for ever; with it, an image that was not confirmed before the next restart gives way
to the previous one. espflash's bundled bootloader for the ESP32-P4 has rollback off.

`bootloader.bin` is committed: building it needs ESP-IDF, which the dev shell doesn't have, and it
changes with a new ESP-IDF only. `firmware/cam-p4/tools/flash-usb.sh` flashes it, and `cam-p4`
compares it with the board's at every start (`ota.layout`). It is never updated over Ethernet.

|What|Value|
|---|---|
|ESP-IDF|`9a97f6c54ec638111ce55cd36581b3c192f15207`, the commit of espflash 4.7.0's bootloaders|
|Settings|`sdkconfig.defaults`: espflash's for `esp32p4-v3`, plus `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`|
|Room|0x2000 to 0x8000, where the partition table starts: 24,576 bytes at most|

## Building it

```sh
firmware/bootloader/build.sh           # bootloader.bin and its SHA-256
firmware/bootloader/build.sh --stock   # without our settings: target/bootloader/stock.bin
```

The script fetches ESP-IDF at that commit and builds in a Nix environment that looks like an
ordinary Linux (`fhs.nix`), because ESP-IDF's prebuilt tools need one. It takes 5 GB of disk and
several GB of memory: a computer with 7.6 GB ran out. It needs only this directory and `flake.lock`,
at the same paths, so another computer with Nix can build it.

**Check of the recipe:** the `--stock` build is byte for byte espflash 4.7.0's
`esp32p4-v3-bootloader.bin`. Repeat it after a change of the ESP-IDF commit, which should follow the
espflash version of the dev shell.

After a new `bootloader.bin`, every board needs `flash-usb.sh` again: until then `ota.layout` fails
on it and it refuses updates.
