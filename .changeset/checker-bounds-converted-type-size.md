---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen-semantic: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
---

**An extract with the checker on no longer expands a huge type into megabytes of output.** A type made of more than 500 nested types (about 20 KB of JSON) is cut to its name, as types nested too deep already are.

- Why it matters: an extract of Chakra's own source took 42 GB on 0.11.0, because each style-system prop (`_hover`, `css`) expanded to about 25 MB. Its JSON is now 3.7 MiB (was 47.8), Mantine's 11.6 MiB (was 54.6), and Mantine's peak memory is a third lower.
- Limit: the cut shows as a depth truncation (`truncated`, limit `depth`).
- Limit: only types past that size change. A union of literals, which a Select control lists, is never that large in Mantine, Chakra, React Spectrum, Ant Design or shadcn.
