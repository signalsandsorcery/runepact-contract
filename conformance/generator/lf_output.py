"""LF on stdout on every OS.

A tool's JSON or TSV goes to stdout, and musicians redirect it: `join-worksheet ... > Joins.tsv`. On Windows a
text-mode stdout turns every "\\n" into "\\r\\n", so the same command wrote different bytes there. Every tool calls
lf_stdout() before it runs, which keeps "\\n" as it is on stdout and stderr.
"""

import sys


def lf_stdout():
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(newline="\n")
