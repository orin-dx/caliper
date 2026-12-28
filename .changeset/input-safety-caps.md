---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**Hostile or broken source files are refused with a diagnostic instead of crashing or hanging a run.** A file that would overflow the parser's stack, or that is not a bounded regular file, no longer takes the build, Vite or Storybook process down with it.

- A file nested more than 512 levels deep is refused with an `EXCESSIVE_NESTING` error. Deep generics, `?:` chains, template `${...}` interpolations and runs of `!`, `-` or `typeof` count, not only brackets. Before, they overflowed the stack and aborted the process. The limit was 2,000 levels of brackets only, and none of 160,000 `.ts` files in the five corpora and their `node_modules` counts over 512.
- A project source file over 32 MiB, or one that is not a regular file (a symlink to a device such as `/dev/zero`), is not read: it gets an `IO_ERROR` diagnostic and declares nothing. The files of dependencies under `node_modules` are not covered yet.
- A component attached to another along many paths (`A.x = B; A.y = B; B.x = C; B.y = C; …`) keeps its first 32 export paths and an info diagnostic says how many components were cut. Forty such levels never finished.
- The `.d.ts` parse cache is written through a randomly named temporary file, so a symlink planted at a predictable name is not written through, and it is read only if it is a regular file under its size limit. The cache file is now readable by its owner only.

**Limits:** the nesting count skips nothing, so brackets inside a string or comment count (a 72 KB markdown string counts 257), and a string of closers placed between openers lowers it. Conditionals and generics end at a `;` or `,`, so a file written without semicolons needs fewer than 512 of them in one block. Long chains with no brackets (`a.b.c.…`, `1 + 1 + …`, `x => x => …`, nested JSX) are not counted and can still overflow the parser at several thousand links.
