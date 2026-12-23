# espion-ota

The logic of `cam-p4`'s firmware updates, without the hardware: no_std, no heap, no esp dependency.
The board's side of it is `firmware/cam-p4/src/update.rs`, the protocol `espion_proto::mgmt`
([docs/protocol.md](../../docs/protocol.md#board-management)).

Two slots hold an image each (A/B). An update writes the slot that is not running, checks it and
selects it. The bootloader ([firmware/bootloader](../bootloader/README.md)) starts it once, on trial:
unless the image confirms itself before the next restart, whatever its cause, the bootloader goes back
to the other slot.

|Module|What|
|---|---|
|`layout`|Where everything lies in flash (`firmware/cam-p4/partitions.csv`), and the check of the partition table|
|`otadata`|The two records the bootloader picks the slot from: reading them by its rules, selecting, confirming, giving up|
|`image`|The header and application descriptor of an image|
|`transfer`|An update on its way into a slot: chunks collected into flash sectors, repeats harmless; the whole slot read back and hashed at the end|
|`crash`|The crash report and the count of crash restarts in a row, kept in RAM across a restart|
|`sim`|Feature `sim`: the tests' flash and bootloader model, also behind the simulated boards of `host/espion-bringup`|

## Why not esp-bootloader-esp-idf's update functions

With version 0.6.0:

- They write a record's sequence number and its state in two passes. Power lost in between starts the
  new image with an old state, without rollback. Here the sequence number goes last: until it is there
  the record is invalid and the old slot runs.
- One damaged record makes them refuse everything. The bootloader copes with it, and so does `otadata`.
- They confirm the *selected* slot. After the bootloader skipped a damaged image, that is not the one
  running.

## Tests

`cargo test`: a flash that only clears bits and loses power at a chosen operation, half-way through
it, and a model of ESP-IDF v6.1's choice of the slot. The main test cuts the power after every single
flash operation of an update, its confirmation and its rollback: a good image always starts, and the
next update works.
