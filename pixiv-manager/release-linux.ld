/* The release binaries abort on panic. Keep unwind information in test,
   debug and profiling binaries, where backtraces and stack walks matter. */
SECTIONS {
  /DISCARD/ : { *(.eh_frame .eh_frame_hdr) }
}
INSERT AFTER .text;
