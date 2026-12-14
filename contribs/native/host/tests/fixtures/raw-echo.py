#!/usr/bin/env python3
"""Raw byte sidecar fixture: no framing, no lines.

Reads stdin to EOF, echoes every byte to stdout, writes one stderr
diagnostic, then exits 7 when --fail is passed and 0 otherwise. The
blocking read-until-EOF is what makes the caller's timeout-vs-eof
separation observable: before stdin closes the child has produced
nothing.
"""
import sys

data = sys.stdin.buffer.read()
sys.stdout.buffer.write(data)
sys.stdout.buffer.flush()
sys.stderr.write("raw-echo: eof\n")
sys.stderr.flush()
sys.exit(7 if "--fail" in sys.argv[1:] else 0)
