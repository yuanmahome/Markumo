import { Fragment, Slice, type Node } from 'prosemirror-model'
import { parseMarkdown, sameBlockSemantics, type SourceBlock } from './MarkdownParser'
import { patchTable, patchContainedTables, sameTables, serializeBlock, serializeEscapedBlock } from './MarkdownSerializer'
import { isTrailingParagraph, withoutTrailingParagraph } from './TrailingParagraph'
import { isBlankParagraphNode } from '../blankLines'
import { patchParagraphJoin, patchParagraphSplit, patchSourceBlock, sourceTextPosition } from './patchSourceBlock'
import { textPatch, type SourcePatch } from './sourcePatch'
import { parseFormattingSource } from './inlineFormatting'
import { frontMatterEnd } from '../frontmatter/frontMatterParser'
export { textPatch, type SourcePatch } from './sourcePatch'
function containsTable(node:Node) {
  let found = false
  node.descendants(child => { if (child.type.name === 'table') found = true })
  return found
}
const positionIndexes = new WeakMap<readonly SourceBlock[], Float64Array>()
function positions(blocks: readonly SourceBlock[]) {
  let index = positionIndexes.get(blocks)
  if (!index) {
    index = new Float64Array(blocks.length + 1)
    for (let i = 0; i < blocks.length; i++) index[i + 1] = index[i] + blocks[i].node.nodeSize
    positionIndexes.set(blocks, index)
  }
  return index
}
function blockAt(blocks: readonly SourceBlock[], pos: number) {
  const index = positions(blocks)
  let a = 0, b = blocks.length
  while (a < b) { const mid = (a + b) >>> 1; if (index[mid + 1] <= pos) a = mid + 1; else b = mid }
  return a
}
interface PreparedSource { source: string; patch: SourcePatch | null; definitionsChanged: boolean; bridge: MarkdownSourceBridge; commit(): void }
export class MarkdownSourceBridge {
  source:string; doc:Node; blocks:SourceBlock[]; tail:string; environment:Record<string,unknown>
  constructor(source:string,previous?:{blocks:readonly SourceBlock[];environment:Record<string,unknown>}){this.source=source;const parsed=parseMarkdown(source,{},previous);this.doc=parsed.doc;this.blocks=parsed.blocks;this.tail=parsed.tail;this.environment=parsed.environment}
  /** Reparse isolated text blocks in the existing reference environment. */
  static fromSource(source:string,previous:MarkdownSourceBridge,change:SourcePatch|null){
    if(change&&!/[\r\n]/.test(change.insert)&&!/[\r\n]/.test(previous.source.slice(change.from,change.to))){
      const index=previous.blocks.findIndex(block=>!block.blank&&change.from>=block.from&&change.to<=block.to&&['paragraph','heading'].includes(block.node.type.name))
      if(index>=0){
        const old=previous.blocks[index],raw=old.raw.slice(0,change.from-old.from)+change.insert+old.raw.slice(change.to-old.from)
        const next=previous.blocks[index+1], blankSeparator=/\r?\n[ \t]*\r?\n/
        // Adjacent blocks can absorb a changed line without the edit touching
        // a newline (e.g. a title on the next line of a link definition).
        if((index>0&&!blankSeparator.test(old.prefix))||(next&&!blankSeparator.test(next.prefix))||
          (/^---\r?\n/.test(source)&&previous.blocks[0]?.node.attrs.kind!=='yaml'&&frontMatterEnd(source))){
          return new MarkdownSourceBridge(source,previous)
        }
        const parsed=parseMarkdown(raw,previous.environment)
        if(parsed.blocks.length===1&&parsed.blocks[0].raw===raw&&parsed.blocks[0].node.type===old.node.type&&JSON.stringify(parsed.environment)===JSON.stringify(previous.environment)){
          const delta=change.insert.length-(change.to-change.from),node=parsed.blocks[0].node
          const blocks=previous.blocks.map((block,at)=>at<index?block:at>index?{...block,from:block.from+delta,to:block.to+delta}:{...block,to:block.to+delta,raw,node:node.type.create({...node.attrs,sourceId:old.id},node.content,node.marks)})
          const next=Object.create(MarkdownSourceBridge.prototype) as MarkdownSourceBridge
          Object.assign(next,{source,blocks,doc:previous.doc.copy(Fragment.from(blocks.map(block=>block.node))),tail:previous.tail,environment:previous.environment})
          return next
        }
      }
    }
    return new MarkdownSourceBridge(source,previous)
  }
  /** Prepare without mutating; commit only after the canonical document accepts
   * the patch against the exact expected source revision. */
  prepare(doc:Node, inlinePatch?:SourcePatch): PreparedSource {
    const canonical = withoutTrailingParagraph(doc)
    const start = this.doc.content.findDiffStart(canonical.content)
    const end = this.doc.content.findDiffEnd(canonical.content)
    const eol = this.source.match(/\r?\n/)?.[0] || '\n'
    if (start !== null && end && canonical.childCount === this.blocks.length) {
      const index = blockAt(this.blocks, start), old = this.blocks[index]
      const node = index < canonical.childCount ? canonical.child(index) : undefined
      const offset = positions(this.blocks)[index]
      if (old && node && !old.blank && node.type === old.node.type && node.attrs.sourceId === old.id &&
          end.a <= offset + old.node.nodeSize && end.b <= offset + node.nodeSize) {
        // Validate only the changed structure using the established lossless
        // serializer. Every source span outside it stays byte-for-byte intact.
        const local = Object.assign(Object.create(MarkdownSourceBridge.prototype) as MarkdownSourceBridge, {
          source: old.raw, doc: this.doc.type.create(null, old.node),
          blocks: [{ ...old, from: 0, to: old.raw.length, prefix: '' }], tail: '', environment: this.environment,
        })
        const patch = inlinePatch ? { ...inlinePatch, from: inlinePatch.from - old.from, to: inlinePatch.to - old.from } : undefined
        const prepared = local.prepareFull(this.doc.type.create(null, node), patch, undefined, eol)
        if (!prepared.definitionsChanged && prepared.bridge.blocks.length === 1 && !prepared.bridge.blocks[0].blank) {
          const delta = prepared.source.length - old.raw.length
          const source = this.source.slice(0, old.from) + prepared.source + this.source.slice(old.to)
          const blocks = this.blocks.map((block, at) => at < index ? block : at === index
            ? { ...old, raw: prepared.source, to: old.to + delta, node }
            : { ...block, from: block.from + delta, to: block.to + delta })
          const bridge = Object.assign(Object.create(MarkdownSourceBridge.prototype) as MarkdownSourceBridge, {
            source, doc: canonical, blocks, tail: this.tail, environment: this.environment,
          })
          const globalPatch = prepared.patch ? { ...prepared.patch, from: prepared.patch.from + old.from, to: prepared.patch.to + old.from } : null
          return { source, patch: globalPatch, definitionsChanged: false, bridge, commit: () => { Object.assign(this, bridge) } }
        }
      }
    }
    const boundary = start === null || inlinePatch ? undefined : this.patchParagraphBoundary(canonical, blockAt(this.blocks, start), eol)
    return this.prepareFull(doc, inlinePatch, boundary, eol)
  }
  private patchParagraphBoundary(doc: Node, index: number, eol: string) {
    const count = doc.childCount - this.doc.childCount
    if (Math.abs(count) !== 1) return
    const old = this.blocks[index]
    const left = doc.maybeChild(index)
    if (!old || old.blank || old.node.type.name !== 'paragraph' || left?.type !== old.node.type || left.attrs.sourceId !== old.id) return
    if (count === 1) {
      const right = doc.maybeChild(index + 1)
      if (right?.type !== left.type || isBlankParagraphNode(left) || isBlankParagraphNode(right) ||
        !left.content.append(right.content).eq(old.node.content)) return
      const split = patchParagraphSplit(old.node, left, right, old.raw, eol + eol, this.environment)
      if (split) return new Map([[left, split[0]], [right, split[1]]])
    } else {
      const right = this.blocks[index + 1]
      if (!right || right.blank || right.node.type !== left.type || !old.node.content.append(right.node.content).eq(left.content)) return
      const joined = patchParagraphJoin(old.raw, right.raw, left, this.environment)
      if (joined !== undefined) return new Map([[left, joined]])
    }
  }
  private prepareFull(doc:Node, inlinePatch?:SourcePatch, boundary?: ReadonlyMap<Node, string>, eol = this.source.match(/\r?\n/)?.[0] || '\n'): PreparedSource {
    const byId=new Map(this.blocks.map(b=>[b.id,b])),used=new Set<string>(),blocks:SourceBlock[]=[]
    // Remove only the source lines represented by editable gap paragraphs.
    // The remaining prefix is the original Markdown block separator, including
    // its exact EOL spelling. It is emitted once per gap, never per paragraph.
    const separators=new Map<string,string>()
    const gaps=new Map<string,{blanks:SourceBlock[];tail:string}>()
    let gapBlanks:SourceBlock[]=[]
    let separator='',firstId:string|undefined
    for(const block of this.blocks){
      separator+=block.prefix
      if(block.blank){gapBlanks.push(block);continue}
      firstId??=block.id
      gaps.set(block.id,{blanks:gapBlanks,tail:block.prefix});gapBlanks=[]
      separators.set(block.id,separator);separator=''
    }
    const originalTail=separator+this.tail
    const tailGap={blanks:gapBlanks,tail:this.tail}
    const entries:{node:Node;id:string;old?:SourceBlock;raw:string;blank:boolean}[]=[]
    let source='',definitionsChanged=false,inlineApplied=false
    doc.forEach(node=>{
      if(isTrailingParagraph(node) && !node.content.size)return
      const id=node.attrs.sourceId as string,old=id&&!used.has(id)?byId.get(id):undefined
      if(id)used.add(id)
      let inlineRaw:string|undefined
      if(old && inlinePatch && (!inlinePatch.blockId||inlinePatch.blockId===old.id) && inlinePatch.from>=old.from && inlinePatch.to<=old.to){
        const candidate=old.raw.slice(0,inlinePatch.from-old.from)+inlinePatch.insert+old.raw.slice(inlinePatch.to-old.from)
        const parsed=parseMarkdown(candidate,this.environment).doc
        if(parsed.childCount===1){
          const parsedNode=parsed.firstChild!
          if(sameBlockSemantics(parsedNode,node))inlineRaw=candidate
        }
        // During HTML composition an incomplete tag is still an editable raw
        // atom. Validate the exact old raw range AND the sole changed PM atom;
        // never accept an arbitrary replacement merely because it is HTML.
        if(inlineRaw===undefined&&inlinePatch.htmlOrdinal!==undefined){
          let ordinal=0,found=false
          const replace=(current:Node):Node=>{
            if(current.type.name==='html_inline'&&ordinal++===inlinePatch.htmlOrdinal){
              if(current.attrs.source!==old.raw.slice(inlinePatch.from-old.from,inlinePatch.to-old.from))return current
              found=true;return current.type.create({...current.attrs,source:inlinePatch.insert},current.content,current.marks)
            }
            if(current.isLeaf)return current
            return current.copy(Fragment.from(current.content.content.map(replace)))
          }
          if(replace(old.node).eq(node)&&found)inlineRaw=candidate
        }
        if (inlineRaw === undefined && inlinePatch.imageDraft) {
          const { from, to } = inlinePatch.imageDraft
          // Accept only the exact image/text atom being edited, with all other
          // content unchanged. Incomplete syntax is real canonical source too.
          const previous = old.node.slice(from, to).content
          if (previous.childCount === 1 && ['image', 'image_source'].includes(previous.firstChild!.type.name)) {
            const draft = node.type.schema.nodes.image_source.create({ source: inlinePatch.insert }, null, previous.firstChild!.marks)
            if (old.node.replace(from, to, new Slice(Fragment.from(draft), 0, 0)).eq(node)) inlineRaw = candidate
          }
        }
        if (inlineRaw === undefined && inlinePatch.inlineEdit) {
          const { from, to, inherited } = inlinePatch.inlineEdit
          const content = parseFormattingSource(inlinePatch.insert, inherited, this.environment)
          // Preserve partial delimiters as real source, proving that only the
          // exact inline span changed. Surrounding structure remains validated.
          if (content && from >= 0 && to >= from && to <= old.node.content.size &&
            old.node.replace(from, to, new Slice(content, 0, 0)).eq(node)) inlineRaw = candidate
        }
        if(inlineRaw===undefined)throw new Error('局部源码与文档节点不一致，拒绝修改。')
        inlineApplied=true
      }
      const blank=isBlankParagraphNode(node)
      // A blank gap paragraph owns only its separator lines. Once it holds real
      // content it becomes an ordinary block, so patching the old `"\n\n"` in
      // place would keep those bytes AND add the next block's separator, saving
      // two extra blank lines. Patch against the separator-free raw instead; a
      // zero-byte gap keeps the ordinary path so typed delimiters stay literal.
      const promotingBlank=!!old?.blank&&!blank&&/[\r\n]/.test(old.raw)
      const patchBase=promotingBlank?old!.raw.replace(/(?:\r?\n)+$/,''):old?.raw
      const blockEol=old?.raw.match(/\r?\n/)?.[0] || eol
      const serialize = (escaped = false) => (escaped ? serializeEscapedBlock(node) : serializeBlock(node)).replace(/\r?\n/g,blockEol)
      let raw=inlineRaw??boundary?.get(node)??(old?.node.eq(node)?old.raw:old?(patchSourceBlock(old.node,node,patchBase!,this.environment,blockEol)??patchContainedTables(old.node,node,old.raw)??(node.type.name==='table'&&old.node.type===node.type?patchTable(old.node,node,old.raw):null)??serialize()):serialize())
      if(!old?.node.eq(node)){
        const matches = (value: string) => {
          const parsed = parseMarkdown(value, this.environment).doc
          return parsed.childCount === 1 && sameBlockSemantics(parsed.firstChild!, node)
        }
        if (['bullet_list', 'ordered_list'].includes(node.type.name) && !containsTable(node)) {
          if (!matches(raw)) {
            raw = serialize()
            if (!matches(raw)) {
              raw = serialize(true)
              if (!matches(raw)) throw new Error('列表结构无法保存为一致的 Markdown，已取消本次修改。')
            }
          }
        } else if (promotingBlank && !matches(raw)) {
          const escaped = serialize(true)
          if (matches(escaped)) raw = escaped
        }
        let hasTable=false
        node.descendants(child=>{if(child.type.name==='table')hasTable=true})
        if(node.type.name==='table')hasTable=true
        if(hasTable){
          const expected=node.type.schema.nodes.doc.create(null,node)
          let restored=parseMarkdown(raw,this.environment).doc
          if(!sameTables(expected,restored)){
            raw=serialize()
            restored=parseMarkdown(raw,this.environment).doc
          }
          if(!sameTables(expected,restored))throw new Error('表格无法保存为可恢复的 Markdown，已取消本次修改。')
        }
      }
      // A paragraph promoted from the trailing placeholder has no old source
      // block yet. Preserve its first typed '[' instead of serializing '\[';
      // otherwise a later completed link looks author-escaped. Prove the whole
      // paragraph semantics before accepting the unescaped spelling.
      if(!old&&!boundary?.has(node)&&node.type.name==='paragraph'&&node.childCount&&node.content.content.every(child=>child.isText)){
        const candidate=node.textContent,parsed=parseMarkdown(candidate,this.environment).doc,first=parsed.firstChild
        if(parsed.childCount===1&&first&&sameBlockSemantics(first,node))raw=candidate
      }
      if(blank)raw=old?.blank&&old.node.eq(node)?old.raw:node.textContent+eol+eol
      entries.push({node,id,old,raw,blank})
      if(node.type.name==='protected_source' && !old?.node.eq(node) && (node.attrs.kind === 'reference' || old?.node.attrs.kind === 'reference' || /^\s*\[[^\]]+\]:/m.test(raw)))definitionsChanged=true
    })
    const emit=(entry:typeof entries[number],prefix:string)=>{
      source+=prefix;const from=source.length;source+=entry.raw
      blocks.push({id:entry.id,from,to:source.length,raw:entry.raw,prefix,node:entry.node,blank:entry.blank || undefined})
    }
    // Structural bytes can sit AFTER an editable span too (odd-length gaps,
    // or a space/tab line). Keep them in their original order around surviving
    // spans, instead of collecting every prefix at the start of the gap.
    const gapLayout=(pending:typeof entries,prefix:string,gap?:{blanks:SourceBlock[];tail:string})=>{
      const ids=new Set(pending.filter(entry=>entry.old?.blank).map(entry=>entry.id))
      const prefixes=new Map<string,string>();let carry=''
      for(const block of gap?.blanks || []){
        carry+=block.prefix
        if(ids.has(block.id)){prefixes.set(block.id,carry);carry=''}
      }
      if(!prefixes.size)return {prefixes:pending.map((_,i)=>i===0?prefix:''),tail:''}
      carry+=gap!.tail
      const result=pending.map(entry=>prefixes.get(entry.id)||'')
      // A newly inserted paragraph before the first surviving span shares its
      // leading separator; it must not acquire another copy of that separator.
      const first=pending.findIndex(entry=>prefixes.has(entry.id))
      if(first>0){result[0]=result[first];result[first]=''}
      return {prefixes:result,tail:carry}
    }
    let pending:typeof entries=[],hasContent=false
    for(const entry of entries){
      if(entry.blank){pending.push(entry);continue}
      const original=entry.old&&!entry.old.blank?separators.get(entry.id):undefined
      let prefix=hasContent?(original || eol+eol):(entry.id===firstId?original || '':'')
      if(pending.length){
        const layout=gapLayout(pending,prefix,gaps.get(entry.id))
        prefix=layout.prefixes[0]
        // Minimal Markdown may have just one terminator between blocks. An
        // inserted paragraph still needs its own span beyond the normal
        // separator. A whitespace-bearing line remains actual user content.
        if(hasContent&&!pending[0].node.textContent){
          const count=(prefix.match(/\n/g)||[]).length
          if(count<2)prefix+=eol.repeat(2-count)
        }
        layout.prefixes[0]=prefix
        pending.forEach((blank,index)=>{
          if(!blank.raw.endsWith('\n'))blank.raw=blank.node.textContent+eol+eol
          emit(blank,layout.prefixes[index])
        })
        emit(entry,layout.tail);pending=[]
      }else emit(entry,prefix)
      hasContent=true
    }
    let tail=originalTail
    if(pending.length){
      // The final editable position in a whitespace-only document owns no
      // bytes. Preserve existing spans; only a newly inserted final position
      // is zero-byte. Moving that position into the interior materializes a
      // complete paragraph span, just like an ordinary Enter.
      if(!hasContent){
        pending.forEach((entry,index)=>{
          if(index===pending.length-1 && !entry.old)entry.raw=entry.node.textContent
          else if(index<pending.length-1&&!entry.raw.endsWith('\n'))entry.raw=entry.node.textContent+eol+eol
        })
      }else{
        pending.forEach((entry,index)=>{
          if(!entry.raw.endsWith('\n')&&(index<pending.length-1||!entry.raw))entry.raw=entry.node.textContent+eol+eol
        })
      }
      const prefix=hasContent?(originalTail || eol):''
      const layout=gapLayout(pending,prefix,tailGap)
      pending.forEach((entry,index)=>emit(entry,layout.prefixes[index]))
      tail=layout.tail
    }
    if(inlinePatch&&!inlineApplied)throw new Error('局部源码目标已失效，拒绝修改。')
    source+=tail
    const patch=textPatch(this.source,source)
    if(this.blocks.some(block=>!used.has(block.id)&&(block.node.attrs.kind === 'reference'||/^\s*\[[^\]]+\]:/m.test(block.raw))))definitionsChanged=true
    const bridge = Object.assign(Object.create(MarkdownSourceBridge.prototype) as MarkdownSourceBridge, {
      source, doc: withoutTrailingParagraph(doc), blocks, tail,
      environment: definitionsChanged ? parseMarkdown(source).environment : this.environment,
    })
    return {source,patch,definitionsChanged,bridge,commit:()=>{Object.assign(this,bridge)}}
  }
  sourcePosition(pos:number){
    const index = blockAt(this.blocks, pos), b = this.blocks[index]
    if (b) {
      const offset = positions(this.blocks)[index]
      const local=Math.max(0,pos-offset-1)
      const mapped=sourceTextPosition(b.node,b.raw,local)
      return Math.min(b.to,b.from+mapped)
    }
    return this.source.length
  }
  documentPosition(sourcePos:number){
    let a = 0, end = this.blocks.length
    while (a < end) { const mid = (a + end) >>> 1; if (this.blocks[mid].to < sourcePos) a = mid + 1; else end = mid }
    while (a < this.blocks.length && this.blocks[a].to === sourcePos && this.blocks[a].blank) a++
    const b = this.blocks[a]
    if (b) {
      const offset = positions(this.blocks)[a]
      let local=Math.max(0,sourcePos-b.from)
      local=sourceTextPosition(b.node,b.raw,local,true)
      return Math.min(offset+b.node.nodeSize-1,offset+1+local)
    }
    return Math.max(0,this.doc.content.size-1)
  }
}
