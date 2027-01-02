---
cargo/caliper-docgen: minor
cargo/caliper-docgen-core: minor
cargo/caliper-docgen-napi: minor
npm/caliper-docgen: minor
npm/caliper-docgen-napi: minor
---

**TOON output (`extract --format toon`, `sessionComponentToon`) now quotes and escapes its tables as the TOON 4.4 spec requires.** A TOON parser reads every cell back as the text Caliper wrote, so an agent or script that decodes the tables gets the right value.

- Why it matters: before, a cell was quoted only when it held a comma, quote or newline. A cell such as `(value: string) => void`, a default of `-1` or `true`, or a path with `[id]` was written bare, and a TOON parser read it as a key, a number or a boolean. A backslash was not escaped.
- What changed in the output:
  - Table headers lose the space before the field list: `props[3]{name,required,...}:`, not `props[3] {name,required,...}:`.
  - An empty cell is `""`, not nothing: `size,false,string,"",ButtonProps,""`.
  - A cell is in double quotes when it holds `:`, `,`, `"`, `\`, a bracket or brace, starts with `-` or `#`, or reads as a number, `true`, `false` or `null`: `"(value: string) => void"`, `"[]"`, `"-1"`. Inside the quotes, `"`, `\` and control characters are escaped as in JSON.
  - The `filePath`, `description` and `discriminant` lines follow the same quoting: `description: "Use it: twice"`.
- Limits: the `component:`, `diagnostics` and `stats` lines keep their layout. TOON stays lossy: long unions are still cut and descriptions lose their line breaks.

**Action:** a script that reads Caliper's TOON with its own parser must accept the header without the space and read `""` and quoted cells; a TOON 4.4 parser needs no change.
