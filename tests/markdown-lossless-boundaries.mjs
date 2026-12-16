import assert from 'node:assert/strict'
import { chromium } from 'playwright'
import { createServer } from 'vite'

const server = await createServer({ server: { host: '127.0.0.1', port: 0, hmr: false, watch: null } })
await server.listen()
let browser
try {
  browser = await chromium.launch()
  const page = await browser.newPage()
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  await page.route('**/markdown-lossless-fixture', route => route.fulfill({
    contentType: 'text/html', body: '<!doctype html><main style="height: 680px"></main>',
  }))
  await page.goto(new URL('markdown-lossless-fixture', server.resolvedUrls.local[0]).href)
  await page.evaluate(async () => {
    const { DocumentManager } = await import('/src/editor/core/DocumentManager.ts')
    const { MarkdownSourceBridge, textPatch } = await import('/src/editor/markdown/wysiwyg/MarkdownSourceBridge.ts')
    const { sameBlockSemantics } = await import('/src/editor/markdown/wysiwyg/MarkdownParser.ts')
    let manager, id
    window.markdownTest = {
      setup(text) {
        manager?.dispose()
        manager = new DocumentManager([])
        manager.setDefaultMarkdownMode('live')
        manager.setCaretAnimation('off')
        id = manager.openFile({ token: 'fixture', path: 'C:/fixture/note.md', name: 'note.md', text,
          version: 'fixture', encoding: 'UTF-8', bom: false, eol: 'LF', readOnly: false })
        manager.mountPane(document.querySelector('main'), 'main')
      },
      ready() { return manager.activeLiveEditor?.bridge.source === manager.getText(id) },
      caret(needle, offset) {
        const view = manager.activeLiveEditor.view
        let found
        view.state.doc.descendants((node, at) => {
          if (found === undefined && node.isText && node.text.includes(needle)) found = at + node.text.indexOf(needle) + offset
        })
        if (found === undefined) throw new Error(`Missing caret target ${needle}`)
        view.dispatch(view.state.tr.setSelection(view.state.selection.constructor.create(view.state.doc, found)))
        view.focus()
      },
      snapshot() {
        const { text, metadata } = manager.saveSnapshot(id)
        const live = manager.activeLiveEditor.bridge
        return { text, dirty: metadata.dirty, roundTrips: sameBlockSemantics(live.doc, new MarkdownSourceBridge(text).doc) }
      },
      mode(mode) { manager.setMarkdownMode(id, mode) },
      sourceEdit(before, after) {
        const incremental = MarkdownSourceBridge.fromSource(after, new MarkdownSourceBridge(before), textPatch(before, after))
        const full = new MarkdownSourceBridge(after)
        return sameBlockSemantics(incremental.doc, full.doc) && JSON.stringify(incremental.environment) === JSON.stringify(full.environment)
      },
      localEdit(source, needles) {
        const bridge = new MarkdownSourceBridge(source)
        const positions = new Map()
        bridge.doc.descendants((node, at) => {
          for (const needle of needles) {
            if (node.isText && node.text.includes(needle)) positions.set(needle, at + node.text.indexOf(needle))
          }
        })
        if (positions.size !== needles.length) throw new Error(`Missing edit target in ${needles.join(', ')}`)
        const tr = manager.activeLiveEditor.view.state.constructor.create({ doc: bridge.doc }).tr
        for (const position of positions.values()) tr.insertText('中', tr.mapping.map(position))
        return bridge.prepare(tr.doc).source
      },
      yaml(source) { return new MarkdownSourceBridge(source).blocks[0].node.attrs },
    }
  })

  const snapshot = () => page.evaluate(() => window.markdownTest.snapshot())
  const ready = () => page.waitForFunction(() => window.markdownTest.ready())
  for (const [before, needle, offset, key, after] of [
    ['alpha __bold__ &amp; here  end  \n\n#  after #\n', 'here', 0, 'Enter',
      'alpha __bold__ &amp;&#32;\n\nhere  end  \n\n#  after #\n'],
    ['前 __加粗文字__ 和 &copy;\n', '加粗文字', 2, 'Enter',
      '前 __加粗__\n\n__文字__ 和 &copy;\n'],
    ['A &copy; __one two__ now\n', 'one two', 4, 'Enter',
      'A &copy; __one&#32;__\n\n__two__ now\n'],
    ['first __bold__ &amp;  \n\nsecond _italic_  \n\nend', 'second', 0, 'Backspace',
      'first __bold__ &amp;second _italic_  \n\nend'],
    ['first &#38;\n\nsecond __bold__ and \\*literal\\*\n', 'first &', 7, 'Delete',
      'first &#38;second __bold__ and \\*literal\\*\n'],
  ]) {
    await page.evaluate(before => window.markdownTest.setup(before), before)
    await ready()
    await page.evaluate(({ needle, offset }) => window.markdownTest.caret(needle, offset), { needle, offset })
    await page.keyboard.press(key)
    assert.deepEqual(await snapshot(), { text: after, dirty: true, roundTrips: true }, `${key} at ${needle}`)
    await page.keyboard.press('Control+z')
    await ready()
    assert.deepEqual(await snapshot(), { text: before, dirty: false, roundTrips: true }, 'undo restores source')
    await page.keyboard.press('Control+y')
    await ready()
    assert.deepEqual(await snapshot(), { text: after, dirty: true, roundTrips: true }, 'redo restores source')
    for (const mode of ['source', 'split', 'live']) await page.evaluate(mode => window.markdownTest.mode(mode), mode)
    await ready()
    assert.deepEqual(await snapshot(), { text: after, dirty: true, roundTrips: true }, 'mode cycle preserves source')
  }

  for (const [before, after] of [
    ['[See][id]\n\n[id]: /here\nnext', '[See][id]\n\n[id]: /here\n "title"'],
    ['---\n\nvalue\n... unfinished\n\n# End', '---\n\nvalue\n...\n\n# End'],
    ['---\n\nTitle\n===\n\n# End', '---\n\nTitle\n---\n\n# End'],
    ['# Before\n\nnormal **text**\n\n# After', '# Before\n\nnormal __text__\n\n# After'],
  ]) {
    assert.equal(await page.evaluate(([before, after]) => window.markdownTest.sourceEdit(before, after), [before, after]), true, after)
  }

  for (const [source, needles] of [
    ['~~~lang\r\none\ntwo\r\nthree\n~~~\r\n\r\nend', ['two']],
    ['A __bold__\r\nnext\nthird\r\n\r\nend', ['next']],
    ['> | A | B |\r\n> | --- | --- |\n> | __one__ | two |\n> | next | end |\r\n', ['two', 'next']],
  ]) {
    const edited = await page.evaluate(([source, needles]) => window.markdownTest.localEdit(source, needles), [source, needles])
    const expected = needles.reduce((text, needle) => text.replace(needle, `中${needle}`), source)
    assert.equal(edited, expected, 'local edit preserves mixed line endings')
  }

  const yaml = '---\r\ntitle: Sample\r\n...'
  const attrs = await page.evaluate(source => window.markdownTest.yaml(source), yaml + '\r\n\r\n# Body')
  assert.equal(attrs.kind, 'yaml')
  assert.equal(attrs.source, yaml)
  assert.deepEqual(errors, [])
  console.log('PASS Markdown split/join, undo/redo, mode switching, reference context, front matter, and mixed line endings')
} finally {
  await browser?.close()
  await server.close()
}
