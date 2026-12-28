import type {
  ComponentEntry,
  ExtractionOutput,
  IncrementalUpdate,
  ParsedProp,
  RdtComponentDoc,
  RdtProp,
  WireDiagnostic,
} from 'caliper-docgen-napi'
import { createRelativizer } from './paths.js'

type Relativize = (filePath: string) => string

function mapOwnRecord<T>(record: Record<string, T>, fn: (value: T) => T): Record<string, T> {
  const out: Record<string, T> = {}
  for (const [key, value] of Object.entries(record)) {
    Object.defineProperty(out, key, { value: fn(value), enumerable: true, configurable: true, writable: true })
  }
  return out
}

function relativizeComponent(entry: ComponentEntry, relativize: Relativize): ComponentEntry {
  return {
    ...entry,
    filePath: relativize(entry.filePath),
    ...(Array.isArray(entry.inheritance)
      ? {
          inheritance: entry.inheritance.map((layer) => ({
            ...layer,
            fileName: relativize(layer.fileName),
          })),
        }
      : {}),
  }
}

function relativizeParsedProp(prop: ParsedProp, relativize: Relativize): ParsedProp {
  return {
    ...prop,
    ...(prop.parent ? { parent: { ...prop.parent, fileName: relativize(prop.parent.fileName) } } : {}),
    ...(Array.isArray(prop.declarations)
      ? {
          declarations: prop.declarations.map((decl) => ({
            ...decl,
            fileName: relativize(decl.fileName),
          })),
        }
      : {}),
  }
}

function relativizeDiagnostic(diagnostic: WireDiagnostic, relativize: Relativize): WireDiagnostic {
  return diagnostic.file === null ? diagnostic : { ...diagnostic, file: relativize(diagnostic.file) }
}

/** Returns a copy of `output` with build-machine absolute paths relativized against `root`. */
export function relativizeOutput(output: ExtractionOutput, root: string): ExtractionOutput {
  const relativize = createRelativizer(root)
  return {
    ...output,
    ...(output.components
      ? { components: mapOwnRecord(output.components, (entry) => relativizeComponent(entry, relativize)) }
      : {}),
    ...(output.props ? { props: mapOwnRecord(output.props, (prop) => relativizeParsedProp(prop, relativize)) } : {}),
    ...(Array.isArray(output.diagnostics)
      ? { diagnostics: output.diagnostics.map((diagnostic) => relativizeDiagnostic(diagnostic, relativize)) }
      : {}),
  }
}

/** Returns a copy of `update` with build-machine absolute paths relativized against `root`. */
export function relativizeUpdate(update: IncrementalUpdate, root: string): IncrementalUpdate {
  const relativize = createRelativizer(root)
  return {
    ...update,
    updatedComponents: update.updatedComponents.map((entry) => relativizeComponent(entry, relativize)),
    ...(update.props ? { props: mapOwnRecord(update.props, (prop) => relativizeParsedProp(prop, relativize)) } : {}),
    ...(Array.isArray(update.affectedFiles)
      ? { affectedFiles: update.affectedFiles.map((file) => relativize(file)) }
      : {}),
    ...(Array.isArray(update.diagnostics)
      ? { diagnostics: update.diagnostics.map((diagnostic) => relativizeDiagnostic(diagnostic, relativize)) }
      : {}),
    ...(Array.isArray(update.removedDiagnostics)
      ? {
          removedDiagnostics: update.removedDiagnostics.map((diagnostic) =>
            relativizeDiagnostic(diagnostic, relativize),
          ),
        }
      : {}),
  }
}

function relativizeRdtProp(prop: RdtProp, relativize: Relativize): RdtProp {
  return prop.parent ? { ...prop, parent: { ...prop.parent, fileName: relativize(prop.parent.fileName) } } : prop
}

/** Returns a copy of `docs` with `parent.fileName` relativized against `root`, preserving own `"__proto__"` keys. */
export function relativizeDocgenInfo(
  docs: Record<string, RdtComponentDoc>,
  root: string,
): Record<string, RdtComponentDoc> {
  const relativize = createRelativizer(root)
  return mapOwnRecord(docs, (doc) => ({
    ...doc,
    props: mapOwnRecord(doc.props, (prop) => relativizeRdtProp(prop, relativize)),
  }))
}
