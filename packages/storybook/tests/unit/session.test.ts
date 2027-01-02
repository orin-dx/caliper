import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import { SUPPORTED_SCHEMA_VERSION } from '../../src/schema.js'
import { DocgenSession } from '../../src/session.js'
import { FakeBinding, entry, rdtDoc, warning } from './fake-binding.js'

const src = join('/project', 'src')

describe('DocgenSession.find', () => {
  function sessionWith(components: Record<string, ReturnType<typeof entry>>): Promise<DocgenSession> {
    const session = new DocgenSession({ srcDirs: [src] }, new FakeBinding({ components }))
    return session.fresh().then(() => session)
  }

  it('picks the component the export names in its file', async () => {
    const session = await sessionWith({
      List: entry('List', join(src, 'List.tsx')),
      ListItem: entry('ListItem', join(src, 'List.tsx')),
    })
    expect(session.keyOf(join(src, 'List.tsx'), 'ListItem')).toBe('ListItem')
    expect(session.keyOf(join(src, 'List.tsx'), 'default')).toBeUndefined()
  })

  it('answers a default export with the component the module exports as default', async () => {
    const session = await sessionWith({ Card: entry('Card', join(src, 'Card.tsx'), ['default']) })
    expect(session.keyOf(join(src, 'Card.tsx'), 'default')).toBe('Card')
  })

  it('does not answer a default export with the only component of a file that exports none as default', async () => {
    const session = await sessionWith({ Card: entry('Card', join(src, 'Card.tsx')) })
    expect(session.keyOf(join(src, 'Card.tsx'), 'default')).toBeUndefined()
  })

  it('answers an export under another name with the component the module exports under it, not by display name', async () => {
    const session = await sessionWith({
      Inner: entry('Inner', join(src, 'Tag.tsx'), ['Tag']),
      Tag: entry('Tag', join(src, 'Tag.tsx'), []),
    })
    expect(session.keyOf(join(src, 'Tag.tsx'), 'Tag')).toBe('Inner')
    expect(session.keyOfExport(join(src, 'Tag.tsx'), 'Tag')).toBe('Inner')
    expect(session.keyOf(join(src, 'Tag.tsx'), 'Inner')).toBeUndefined()
  })

  it('tells a sub-component attached to an export from the export and from a component of its name', async () => {
    const session = await sessionWith({
      Menu: entry('Menu', join(src, 'Menu.tsx'), ['default']),
      Item: entry('Item', join(src, 'Menu.tsx'), ['default.Item']),
      'Item (own)': entry('Item', join(src, 'Menu.tsx'), ['Item']),
    })
    expect(session.keyOfExport(join(src, 'Menu.tsx'), 'default')).toBe('Menu')
    expect(session.keyOfExport(join(src, 'Menu.tsx'), 'default', ['Item'])).toBe('Item')
    expect(session.keyOfExport(join(src, 'Menu.tsx'), 'Item')).toBe('Item (own)')
    expect(session.keyOfExport(join(src, 'Menu.tsx'), 'Missing')).toBeUndefined()
  })

  it('returns undefined for an unindexed file instead of guessing by global display name', async () => {
    const session = await sessionWith({
      Button: entry('Button', join(src, 'Button.tsx')),
      'Tab (a/Tab.tsx)': entry('Tab', join(src, 'a', 'Tab.tsx')),
      'Tab (b/Tab.tsx)': entry('Tab', join(src, 'b', 'Tab.tsx')),
    })
    expect(session.keyOf(join(src, 'index.ts'), 'Button')).toBeUndefined()
    expect(session.keyOf(join(src, 'index.ts'), 'Tab')).toBeUndefined()
  })

  it('does not match an unrelated local component for an external node_modules import with the same displayName', async () => {
    const session = await sessionWith({
      Unrelated: entry('Button', join(src, 'Unrelated.tsx'), ['Unrelated']),
    })
    const external = join('/project', 'node_modules', 'external-ui', 'Button.tsx')
    expect(session.keyOf(external, 'Button')).toBeUndefined()
    expect(session.resolveExport(external, 'Button', 'Button')).toBeUndefined()
  })

  it('answers a default export among several components in the file', async () => {
    const path = join(src, 'Missing.tsx')
    const session = await sessionWith({
      ActionNode: entry('ActionNode', path, []),
      Card: entry('Card', path, ['default']),
    })
    expect(session.resolveExport(path, 'default')).toBe('Card')
  })

  it('answers an export under another name', async () => {
    const path = join(src, 'Gone.tsx')
    const session = await sessionWith({
      Inner: entry('Inner', path, ['Tag']),
      Other: entry('Other', path, ['Other']),
    })
    expect(session.resolveExport(path, 'Tag')).toBe('Inner')
    expect(session.resolveExport(path, 'Other')).toBe('Other')
    expect(session.resolveExport(path, 'Inner')).toBeUndefined()
  })

  it('answers a declared export whose display name differs from it', async () => {
    const session = await sessionWith({
      '@mantine/core/ColorPickerThumb': entry('@mantine/core/ColorPickerThumb', join(src, 'Thumb.tsx'), ['Thumb']),
    })
    expect(session.resolveExport(join(src, 'Thumb.tsx'), 'Thumb')).toBe('@mantine/core/ColorPickerThumb')
    expect(session.resolveExport(join(src, 'Thumb.tsx'), 'Hidden')).toBeUndefined()
  })

  it('does not guess among several components when the export names none of them', async () => {
    const session = await sessionWith({
      'ui/Left': entry('ui/Left', join(src, 'Pair.tsx'), ['Left']),
      'ui/Right': entry('ui/Right', join(src, 'Pair.tsx'), ['Right']),
    })
    expect(session.resolveExport(join(src, 'Pair.tsx'), 'Middle')).toBeUndefined()
  })

  it('answers a default export a call wraps as the component the extractor records it for', async () => {
    const path = join(src, 'Table.tsx')
    const session = await sessionWith({
      InternalTable: entry('InternalTable', path, ['default']),
      Other: entry('Other', path, []),
    })
    expect(session.resolveExport(path, 'default')).toBe('InternalTable')
  })

  it('answers the story’s default import of `Object.assign(Root, { Item })` with Root, not with a component of its name', async () => {
    const path = join(src, 'Menu.tsx')
    const session = await sessionWith({
      Root: entry('Root', path, ['default']),
      Item: entry('Item', path, ['default.Item']),
    })
    expect(session.resolveExport(path, 'default', 'Menu')).toBe('Root')
    expect(session.keyOfExport(path, 'default', ['Item'])).toBe('Item')
  })

  it('tells an anonymous default export from a named export of its file name', async () => {
    const path = join(src, 'E.tsx')
    const session = await sessionWith({
      E: entry('E', path, ['E']),
      'E (default)': entry('E (default)', path, ['default']),
    })
    expect(session.keyOfExport(path, 'E')).toBe('E')
    expect(session.keyOfExport(path, 'default')).toBe('E (default)')
    expect(session.resolveExport(path, 'E')).toBe('E')
    expect(session.resolveExport(path, 'default')).toBe('E (default)')
  })

  it('answers a default import by the name the story gave it only when the module records no default export', async () => {
    const path = join(src, 'Panel.tsx')
    const session = await sessionWith({
      Header: entry('Header', path, []),
      Panel: entry('Panel', path, []),
    })
    expect(session.resolveExport(path, 'default', 'Panel')).toBe('Panel')
    expect(session.resolveExport(path, 'default', 'Footer')).toBeUndefined()
    expect(session.resolveExport(path, 'default')).toBeUndefined()
  })

  it('does not take the story’s name for the default export when the module exports another component as default', async () => {
    const path = join(src, 'Panel.tsx')
    const session = await sessionWith({
      Header: entry('Header', path, ['default']),
      Panel: entry('Panel', path, []),
    })
    expect(session.resolveExport(path, 'default', 'Panel')).toBe('Header')
  })

  it('lists the components of a file, to say what a failed lookup chose from', async () => {
    const session = await sessionWith({
      A: entry('A', join(src, 'List.tsx')),
      B: entry('B', join(src, 'List.tsx')),
      C: entry('C', join(src, 'Other.tsx')),
    })
    expect(session.namesIn(join(src, 'List.tsx'))).toEqual(['A', 'B'])
    expect(session.namesIn(join(src, 'Missing.tsx'))).toEqual([])
  })
})

describe('DocgenSession.keyOfMember', () => {
  it('finds a sub-component by its namespace, the one beside the import when several share the name', async () => {
    const session = new DocgenSession(
      { srcDirs: [src] },
      new FakeBinding({
        components: {
          'Select.Option (select)': entry('Select.Option', join(src, 'select', 'Option.tsx')),
          'Select.Option (auto)': entry('Select.Option', join(src, 'auto', 'Option.tsx')),
          'Input.Password': entry('Input.Password', join(src, 'input', 'Password.tsx')),
        },
      }),
    )
    await session.fresh()
    const member = (exportName: string, localName: string, property: string, near: string) =>
      session.keyOfMember({ exportName, localName }, property, join(src, near))
    expect(member('Input', 'Input', 'Password', 'input/index.tsx')).toBe('Input.Password')
    expect(member('Select', 'default', 'Option', 'select/index.tsx')).toBe('Select.Option (select)')
    expect(member('Select', 'Select', 'Option', 'index.tsx')).toBeUndefined()
    expect(member('Select', 'Select', 'Group', 'select/index.tsx')).toBeUndefined()
  })

  it('finds the sub-component attached to the export the namespace names, whatever it is called', async () => {
    const session = new DocgenSession(
      { srcDirs: [src] },
      new FakeBinding({
        components: {
          Menu: entry('Menu', join(src, 'Menu.tsx'), ['default']),
          Item: entry('Item', join(src, 'Menu.tsx'), ['default.Item']),
          'Item (other)': entry('Item', join(src, 'Other.tsx'), ['Item']),
        },
      }),
    )
    await session.fresh()
    const menu = { exportName: 'default', localName: 'Menu' }
    expect(session.keyOfMember(menu, 'Item', join(src, 'Menu.tsx'))).toBe('Item')
    expect(session.keyOfMember(menu, 'Gone', join(src, 'Menu.tsx'))).toBeUndefined()
  })
})

describe('DocgenSession.documentation: the binding decides', () => {
  it("takes an eager or lazy answer's diagnostics as the binding gives them, never the session index's", async () => {
    for (const lazy of [false, true]) {
      // The index still has the structural warning the checker's answer superseded; the answer has the checker's own.
      const binding = new FakeBinding({
        components: { Button: entry('Button', join(src, 'Button.tsx')) },
        diagnostics: [warning(['Button'])],
      })
      binding.docs = { Button: rdtDoc('Button', ['label']) }
      binding.answerDiagnostics.Button = [{ ...warning(['Button']), message: 'the checker could not read a prop' }]
      const session = new DocgenSession({ srcDirs: [src], lazy }, binding)
      await session.fresh()
      expect((await session.documentation('Button')).degradedBy).toEqual(['the checker could not read a prop'])
      binding.answerDiagnostics.Button = [warning(['Button'], 'info')]
      expect((await session.documentation('Button')).degradedBy).toEqual([])
    }
  })

  it('lists each message once, however many diagnostics carry it', async () => {
    const binding = new FakeBinding({ diagnostics: [warning(['Button']), { ...warning(['Button']), line: 3 }] })
    binding.docs = { Button: rdtDoc('Button') }
    const session = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await session.fresh()
    expect((await session.documentation('Button')).degradedBy).toEqual(['Cannot resolve type'])
  })

  it('ignores Object.prototype keys in answers via Object.hasOwn', async () => {
    const binding = new FakeBinding({ components: { Button: entry('Button', join(src, 'Button.tsx')) } })
    binding.docs = { Button: rdtDoc('Button') }
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()
    for (const protoKey of ['toString', 'constructor', '__proto__']) {
      expect(await session.documentation(protoKey)).toEqual({
        doc: undefined,
        degradedBy: [],
        awaitsChecker: false,
        revision: 1,
      })
    }
  })

  it('batches multiple keys into one sessionComponentAnswers call via documentationMany', async () => {
    const binding = new FakeBinding({
      components: {
        List: entry('List', join(src, 'List.tsx')),
        ListItem: entry('ListItem', join(src, 'List.tsx')),
      },
    })
    binding.docs = { List: rdtDoc('List', ['ordered']), ListItem: rdtDoc('ListItem', ['bullet']) }
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()

    const docs = await session.documentationMany(['ListItem', 'List', 'ListItem'])
    expect(binding.answerCalls).toEqual([['ListItem', 'List']])
    expect(docs.get('List')).toEqual({
      doc: rdtDoc('List', ['ordered']),
      degradedBy: [],
      awaitsChecker: false,
      revision: 1,
    })
    expect(docs.get('ListItem')).toEqual({
      doc: rdtDoc('ListItem', ['bullet']),
      degradedBy: [],
      awaitsChecker: false,
      revision: 1,
    })
  })

  it('matches components through symlinked paths via realpath canonicalization', async () => {
    const base = mkdtempSync(join(tmpdir(), 'caliper-sb-symlink-'))
    const realDir = join(base, 'real')
    const linkDir = join(base, 'link')
    try {
      mkdirSync(realDir, { recursive: true })
      const realFile = join(realpathSync(realDir), 'Button.tsx')
      writeFileSync(realFile, 'export function Button() { return null }\n')
      symlinkSync(realDir, linkDir)

      const binding = new FakeBinding({ components: { Button: entry('Button', realFile) } })
      const session = new DocgenSession({ srcDirs: [linkDir] }, binding)
      await session.fresh()

      const linkedFile = join(linkDir, 'Button.tsx')
      expect(session.keyOf(linkedFile, 'Button')).toBe('Button')
      expect(session.resolveExport(linkedFile, 'Button')).toBe('Button')
      expect(session.namesIn(linkedFile)).toEqual(['Button'])
    } finally {
      rmSync(base, { recursive: true, force: true })
    }
  })

  it('closes the native session at most once when close() is called repeatedly', async () => {
    const binding = new FakeBinding({ components: {} })
    let closeCalls = 0
    binding.closeSession = () => {
      closeCalls += 1
      binding.closed = true
    }
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()
    session.close()
    session.close()
    expect(closeCalls).toBe(1)
  })

  it('rejects fresh() after close() and creates no further native session', async () => {
    const binding = new FakeBinding({ components: {} })
    let created = 0
    binding.createSession = () => ++created
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()
    session.close()
    await expect(session.fresh()).rejects.toThrow(/closed/)
    expect(created).toBe(1)
  })
})

describe('DocgenSession.fresh', () => {
  it('initializes once and looks at the files on every call', async () => {
    const binding = new FakeBinding({ components: { Button: entry('Button', join(src, 'Button.tsx')) } })
    const session = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await session.fresh()
    await session.fresh()
    expect(binding.initializations).toBe(1)
    expect(binding.looks).toBe(2)
  })

  it('applies a deleted file, and the update removes its components', async () => {
    const binding = new FakeBinding({ components: { Button: entry('Button', join(src, 'Button.tsx')) } })
    const session = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await session.fresh()
    binding.updates.push({ removedKeys: ['Button'] })
    await session.fresh()
    expect(session.keyOf(join(src, 'Button.tsx'), 'Button')).toBeUndefined()
  })

  it('publishes a renamed component under its new key, and finds it by file and name afterwards', async () => {
    const binding = new FakeBinding({ components: { Button: entry('Button', join(src, 'Button.tsx')) } })
    const session = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await session.fresh()
    expect(session.keyOf(join(src, 'Button.tsx'), 'Button')).toBe('Button')
    binding.updates.push({
      removedKeys: ['Button'],
      updatedKeys: ['PrimaryButton'],
      updatedComponents: [entry('PrimaryButton', join(src, 'Button.tsx'))],
    })
    await session.fresh()
    expect(session.keyOf(join(src, 'Button.tsx'), 'PrimaryButton')).toBe('PrimaryButton')
    expect(session.keyOf(join(src, 'Button.tsx'), 'Button')).toBeUndefined()
  })

  it('ignores an update that is not newer than the one applied', async () => {
    const binding = new FakeBinding({ components: { Button: entry('Button', join(src, 'Button.tsx')) } })
    const session = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await session.fresh()
    binding.updates.push({ removedKeys: ['Button'] })
    await session.fresh()
    const stale = {
      schemaVersion: SUPPORTED_SCHEMA_VERSION,
      revision: 2,
      updatedKeys: ['Button'],
      updatedComponents: [entry('Button', join(src, 'Button.tsx'))],
    }
    binding.ensureFresh = async () =>
      JSON.stringify({ ...stale, removedKeys: [], removedDiagnostics: [], diagnostics: [] })
    await session.fresh()
    expect(session.keyOf(join(src, 'Button.tsx'), 'Button')).toBeUndefined()
  })

  it('shares one look among concurrent callers, and a caller during a look waits for a later one', async () => {
    const binding = new FakeBinding({ components: {} })
    const session = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await session.fresh()
    const before = binding.looks

    let later: Promise<void>[] = []
    // Saved while the first look is under way: only a later look can see it.
    binding.duringLook = () => {
      later = [session.fresh(), session.fresh()]
    }
    await session.fresh()
    await Promise.all(later)
    expect(later).toHaveLength(2)
    expect(binding.looks - before).toBe(2)
  })

  it('passes the extraction options to the binding', async () => {
    const fake = new FakeBinding({})
    const seen: unknown[] = []
    fake.createSession = ((options: unknown) => (seen.push(options), 7)) as never
    const session = new DocgenSession({ srcDirs: [src], skipHtmlProps: true, collapseInheritedProps: 'none' }, fake)
    await session.fresh()
    expect(seen[0]).toMatchObject({ htmlAttributes: 'none', collapseInheritedProps: 'none' })
    const full = new DocgenSession({ srcDirs: [src], skipHtmlProps: true, htmlAttributes: 'full' }, fake)
    await full.fresh()
    expect(seen[1]).toMatchObject({ htmlAttributes: 'full' })
  })

  it('passes exclude and excludePrefixes to the binding as given', async () => {
    const fake = new FakeBinding({})
    const seen: unknown[] = []
    fake.createSession = ((options: unknown) => (seen.push(options), 7)) as never
    await new DocgenSession(
      { srcDirs: [src], exclude: ['legacy/'], excludePrefixes: ['Internal', 'Private'] },
      fake,
    ).fresh()
    expect(seen[0]).toMatchObject({ exclude: ['legacy/'], excludePrefixes: ['Internal', 'Private'] })
    await new DocgenSession({ srcDirs: [src] }, fake).fresh()
    expect((seen[1] as { excludePrefixes?: string[] }).excludePrefixes).toBeUndefined()
  })

  it('leaves the checker to the binding, which starts it by default, and passes its waits', async () => {
    const fake = new FakeBinding({})
    const seen: unknown[] = []
    fake.createSession = ((options: unknown) => (seen.push(options), 7)) as never
    await new DocgenSession({ srcDirs: [src] }, fake).fresh()
    await new DocgenSession({ srcDirs: [src], semanticWaitMs: 80, semanticWaitEmptyMs: 900 }, fake).fresh()
    await new DocgenSession({ srcDirs: [src], checker: false }, fake).fresh()
    expect(seen).toEqual([
      expect.objectContaining({
        checker: undefined,
        semanticWaitMs: undefined,
        semanticWaitEmptyMs: undefined,
      }),
      expect.objectContaining({
        checker: undefined,
        semanticWaitMs: 80,
        semanticWaitEmptyMs: 900,
      }),
      expect.objectContaining({ checker: false }),
    ])
  })

  it('turns the on-disk caches off when told to, and leaves them to the binding otherwise', async () => {
    const fake = new FakeBinding({})
    const seen: unknown[] = []
    fake.createSession = ((options: unknown) => (seen.push(options), 7)) as never
    await new DocgenSession({ srcDirs: [src], cache: false }, fake).fresh()
    await new DocgenSession({ srcDirs: [src] }, fake).fresh()
    expect(seen).toMatchObject([{ cache: false }, { cache: undefined }])
  })
})

describe('DocgenSession, lazy', () => {
  it('asks for lazy resolution by default, and not when told otherwise', async () => {
    const fake = new FakeBinding({})
    const seen: unknown[] = []
    fake.createSession = ((options: unknown) => (seen.push(options), 7)) as never
    await new DocgenSession({ srcDirs: [src] }, fake).fresh()
    await new DocgenSession({ srcDirs: [src], lazy: false }, fake).fresh()
    expect(seen).toMatchObject([{ lazy: true }, { lazy: false }])
  })

  it('resolves a component when documentation asks, and says why its props may be incomplete', async () => {
    const binding = new FakeBinding({
      components: { Button: entry('Button', join(src, 'Button.tsx')), Card: entry('Card', join(src, 'Card.tsx')) },
      diagnostics: [warning(['Button']), warning(['Card'], 'info')],
    })
    binding.docs = { Button: rdtDoc('Button', ['label']), Card: rdtDoc('Card', ['title']) }
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()
    expect(binding.resolved).toEqual([])

    const answered = { awaitsChecker: false, revision: 1 }
    expect(await session.documentation('Button')).toEqual({
      doc: rdtDoc('Button', ['label']),
      degradedBy: ['Cannot resolve type'],
      ...answered,
    })
    expect(await session.documentation('Card')).toEqual({ doc: rdtDoc('Card', ['title']), degradedBy: [], ...answered })
    expect(await session.documentation('Missing')).toEqual({ doc: undefined, degradedBy: [], ...answered })
    expect(binding.resolved).toEqual(['Button', 'Card', 'Missing'])
  })

  it('resolves nothing in the background unless asked, and only in a lazy session', async () => {
    const names = Array.from({ length: 40 }, (_, i) => `C${i}`)
    const binding = new FakeBinding({
      components: Object.fromEntries(names.map((name) => [name, entry(name, join(src, `${name}.tsx`))])),
    })
    binding.docs = Object.fromEntries(names.map((name) => [name, rdtDoc(name)]))
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()
    for (const name of names) await session.documentation(name)
    expect(binding.prefetched).toEqual([])

    await session.prefetch(['C3', 'C1'])
    await session.prefetch([])
    expect(binding.prefetched).toEqual([['C3', 'C1']])

    const eager = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await eager.fresh()
    await eager.prefetch(['C2'])
    expect(binding.prefetched).toEqual([['C3', 'C1']])
  })

  it('takes whether the checker is still answering from the binding, for a lazy and an eager session alike', async () => {
    const binding = new FakeBinding({
      components: { Button: entry('Button', join(src, 'Button.tsx')), Card: entry('Card', join(src, 'Card.tsx')) },
    })
    binding.docs = { Button: rdtDoc('Button', ['label']), Card: rdtDoc('Card', ['title']) }
    binding.pending.add('Button')
    for (const lazy of [true, false]) {
      const session = new DocgenSession({ srcDirs: [src], lazy }, binding)
      await session.fresh()
      expect(await session.documentation('Button')).toEqual({
        doc: rdtDoc('Button', ['label']),
        degradedBy: [],
        awaitsChecker: true,
        revision: 1,
      })
      expect((await session.documentation('Card')).awaitsChecker).toBe(false)
      expect(await session.checkerSettled(['Button'], 5)).toBe(true)
    }
    expect(binding.settles).toEqual([['Button'], ['Button']])
  })

  it('forgets a listed key that has no component, so a lookup names what the file really has', async () => {
    const binding = new FakeBinding({
      components: {
        Card: entry('Card', join(src, 'Card.tsx')),
        CardContext: entry('CardContext', join(src, 'Card.tsx')),
      },
    })
    binding.docs = { Card: rdtDoc('Card') }
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()
    expect(session.namesIn(join(src, 'Card.tsx'))).toEqual(['Card', 'CardContext'])
    expect((await session.documentation('CardContext')).doc).toBeUndefined()
    expect(session.namesIn(join(src, 'Card.tsx'))).toEqual(['Card'])
  })

  it('looks again at where components are after an update that changes keys, and only then', async () => {
    const binding = new FakeBinding({ components: { Button: entry('Button', join(src, 'Button.tsx')) } })
    const session = new DocgenSession({ srcDirs: [src] }, binding)
    await session.fresh()
    expect(binding.initializations).toBe(1)

    await session.fresh()
    expect(binding.initializations).toBe(1)

    binding.output = { components: { PrimaryButton: entry('PrimaryButton', join(src, 'Button.tsx')) } }
    binding.updates.push({ removedKeys: ['Button'], updatedKeys: ['PrimaryButton'] })
    await session.fresh()
    expect(binding.initializations).toBe(2)
    expect(session.keyOf(join(src, 'Button.tsx'), 'PrimaryButton')).toBe('PrimaryButton')
    expect(session.keyOf(join(src, 'Button.tsx'), 'Button')).toBeUndefined()

    binding.updates.push({})
    await session.fresh()
    expect(binding.initializations).toBe(2)
  })

  it('answers an eager session from its published answer through the same call as a lazy one', async () => {
    const binding = new FakeBinding({
      components: { Button: entry('Button', join(src, 'Button.tsx')) },
      diagnostics: [warning(['Button'])],
    })
    binding.docs = { Button: rdtDoc('Button', ['label']) }
    const session = new DocgenSession({ srcDirs: [src], lazy: false }, binding)
    await session.fresh()
    expect(await session.documentation('Button')).toEqual({
      doc: rdtDoc('Button', ['label']),
      degradedBy: ['Cannot resolve type'],
      awaitsChecker: false,
      revision: 1,
    })
    // The native eager session answers from what it published (`published_component`), the checker's props merged.
    expect(binding.resolved).toEqual(['Button'])
  })
})

describe('DocgenSession start failures', () => {
  it('starts again on the next request after the native session could not be created', async () => {
    const binding = new FakeBinding({ components: { Card: entry('Card', join(src, 'Card.tsx'), ['default']) } })
    const create = binding.createSession
    binding.createSession = () => {
      throw new Error('no binding for this platform')
    }
    const session = new DocgenSession({ srcDirs: [src] }, binding)

    await expect(session.fresh()).rejects.toThrow('no binding for this platform')
    binding.createSession = create
    await session.fresh()

    expect(session.keyOf(join(src, 'Card.tsx'), 'default')).toBe('Card')
  })

  it('closes the native session of a start that failed after creating it, and starts a new one next time', async () => {
    const binding = new FakeBinding({ components: { Card: entry('Card', join(src, 'Card.tsx'), ['default']) } })
    const index = binding.initializeSessionIndex
    binding.initializeSessionIndex = async () => {
      throw new Error('index failed')
    }
    const session = new DocgenSession({ srcDirs: [src] }, binding)

    await expect(session.fresh()).rejects.toThrow('index failed')
    expect(binding.closed).toBe(true)
    binding.initializeSessionIndex = index
    await session.fresh()

    expect(session.keyOf(join(src, 'Card.tsx'), 'default')).toBe('Card')
  })
})
