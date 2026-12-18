import assert from 'node:assert/strict'
import { chromium } from 'playwright'
import { createServer } from 'vite'

const destination = '../eladmin/eladmin-system/src/main/java/me/zhengjie/modules/facebook_sync/service/FacebookPixelSyncService.java'
const description = '当前调用 `/{mId}/adspixels`，且先将本地关联置为失活。改为按来源读取关联，根据管理后台的同步任务继续读取数据并处理相关结果。'
const source = [
  '| 现有入口 | 改造要点 |',
  '| --- | --- |',
  `| [FacebookPixelSyncService](${destination}) 和 Quartz | ${description} |`,
  '',
  '| 编号 | 名称 | 说明 |',
  '| --- | --- | --- |',
  '| 1 | Foo | 这是用于验证普通表格中短列仍紧凑的文字说明。 |',
  '',
  '| 文件路径 | 说明 |',
  '| --- | --- |',
  `| \`${destination}\` | ${description} |`,
  '',
  ...[Array.from({ length: 16 }, (_, i) => `Col${i}`), Array(16).fill('---'), Array.from({ length: 16 }, (_, i) => String(i))]
    .map(row => `| ${row.join(' | ')} |`),
].join('\n')

const server = await createServer({ server: { host: '127.0.0.1', port: 0, hmr: false, watch: null }, logLevel: 'error' })
await server.listen()
let browser
try {
  browser = await chromium.launch()
  const page = await browser.newPage({ viewport: { width: 1645, height: 872 } })
  const fixture = await server.transformIndexHtml('/table-layout-fixture', `<!doctype html>
    <main style="height:780px"></main>
    <script type="module">
      import { createApp } from 'vue'
      import SplitPreview from '/src/editor/markdown/splitPreview.vue'
      window.mountTablePreview = (content, typography) => {
        const host = document.createElement('div')
        host.style.cssText = 'height:780px;width:820px'
        document.querySelector('main').style.display = 'none'
        document.body.append(host)
        createApp(SplitPreview, { content, typography }).mount(host)
      }
    </script>`)
  await page.route('**/table-layout-fixture', route => route.fulfill({
    contentType: 'text/html', body: fixture,
  }))
  await page.goto(new URL('table-layout-fixture', server.resolvedUrls.local[0]).href)
  await page.evaluate(async text => {
    const { DocumentManager } = await import('/src/editor/core/DocumentManager.ts')
    await import('/src/styles/main.css')
    const manager = new DocumentManager([])
    manager.setDefaultMarkdownMode('live')
    manager.setCaretAnimation('off')
    const id = manager.openFile({ token: 'fixture', path: 'C:/fixture/note.md', name: 'note.md', text,
      version: 'fixture', encoding: 'UTF-8', bom: false, eol: 'LF', readOnly: false })
    manager.mountPane(document.querySelector('main'), 'main')
    window.tableLayoutTest = {
      split: () => {
        manager.setMarkdownMode(id, 'split')
        window.mountTablePreview(manager.getText(id), manager.getMarkdownTypography())
      },
      text: () => manager.getText(id),
    }
  }, source)

  const measure = table => table.evaluate(element => ({
    width: element.offsetWidth,
    wrapper: element.parentElement.clientWidth,
    scroll: element.parentElement.scrollWidth,
    columns: Array.from(element.rows[0].cells, cell => cell.offsetWidth),
    height: element.offsetHeight,
  }))
  const assertReadable = ({ width, wrapper, columns }, label) => {
    assert(width <= wrapper + 1, `${label}: table exceeds the available width`)
    assert(columns[1] >= width / 3, `${label}: the description column is squeezed`)
  }

  const live = page.locator('.md-prose table')
  await live.first().waitFor()
  assertReadable(await measure(live.first()), 'Live table')
  const compact = await measure(live.nth(1))
  assert(compact.columns[2] > compact.columns[0] * 2, 'Short columns should remain compact')
  const wide = await measure(live.nth(3))
  assert(wide.scroll > wide.wrapper, 'A many-column table should scroll horizontally')

  await page.getByText('FacebookPixelSyncService', { exact: true }).click()
  await page.locator('.md-inline-source-input').waitFor()
  const focused = await measure(live.first())
  assertReadable(focused, 'Expanded link')
  assert(focused.height < 300, 'Expanded link should not make the row excessively tall')

  await page.setViewportSize({ width: 420, height: 872 })
  assertReadable(await measure(live.first()), 'Expanded link in narrow window')
  await page.setViewportSize({ width: 1645, height: 872 })
  await page.waitForFunction(() => typeof window.mountTablePreview === 'function')
  await page.evaluate(() => window.tableLayoutTest.split())
  const preview = page.locator('.split-preview-content table')
  await preview.nth(2).waitFor()
  assertReadable(await measure(preview.first()), 'Split preview')
  assertReadable(await measure(preview.nth(2)), 'Long inline code in split preview')
  assert.equal(await page.evaluate(() => window.tableLayoutTest.text()), source)
  console.log('Markdown table layout passed')
} finally {
  await browser?.close()
  await server.close()
}
