---
cargo/caliper-docgen-core: minor
cargo/caliper-docgen: patch
---

**A parse that had to run on a small stack now says so.** Each file is parsed on a thread with a large stack; where no such thread can be started (a thread or address-space limit, low memory), the parse used to fall back to the caller's 2 MiB stack and report nothing. It now adds a `SMALL_PARSE_STACK` warning that names the file.

- Why it matters: the output is the same, but a file with a very long chain of member accesses, calls or operators can overflow that stack and abort the process. The 512-level nesting limit does not count such a chain.
- What to do: raise the thread limit (`ulimit -u`) or the address-space limit (`ulimit -v`), or free memory, and run again.
- Scripting: the warning makes `--strict` exit `1`. Match on the code `SMALL_PARSE_STACK`, not the message.
- Limit: only a full parse reports it. The lighter scans that read a package's re-exports or written unions run on the same stack without a warning.
