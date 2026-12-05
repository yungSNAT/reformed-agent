import { describe, expect, it } from 'vitest'

import { withLocalSlashCompletions } from '../app/slash/registry.js'
import { completionRequestForInput } from '../hooks/useCompletion.js'

describe('completionRequestForInput', () => {
  it('offers local aliases beside remote matches and keeps subcommand replacement intact', () => {
    const cloud = { text: '/example', display: '/example', meta: 'Remote example' }
    const collision = { text: '/exit', display: 'Exit', meta: 'Old gateway entry' }
    const items = withLocalSlashCompletions('/EX', [collision, cloud])

    expect(items.map(item => item.text)).toEqual(['/exit', '/example'])
    expect(items[0]?.meta).toBe('exit hermes')
    expect(withLocalSlashCompletions('/q', []).map(item => item.text)).toEqual(expect.arrayContaining(['/q', '/quit', '/queue']))
    expect(withLocalSlashCompletions('/skills l', [cloud])).toEqual([cloud])
  })

  it('puts the row the input already names first, so Enter runs it', () => {
    const quick = { text: '/sc', display: '/sc', meta: 'Quick alias' }

    expect(withLocalSlashCompletions('/reload', [])[0]?.text).toBe('/reload')
    expect(withLocalSlashCompletions('/RELOAD', [])[0]?.text).toBe('/reload')
    expect(withLocalSlashCompletions('/sc', [quick])[0]).toEqual(quick)
  })

  it('routes real slash commands to slash completion', () => {
    expect(completionRequestForInput('/help')).toMatchObject({
      method: 'complete.slash',
      params: { local_names: expect.arrayContaining(['help', 'queue', 'q']), text: '/help' },
      replaceFrom: 1
    })
  })

  it('does not route absolute paths through slash completion', () => {
    expect(
      completionRequestForInput('/home/d/Desktop/agenda/CrimsonRed/.hermes/plans/2026-05-04-HANDOFF-NEXT.md')
    ).toMatchObject({
      method: 'complete.path',
      params: { word: '/home/d/Desktop/agenda/CrimsonRed/.hermes/plans/2026-05-04-HANDOFF-NEXT.md' },
      replaceFrom: 0
    })
  })

  it('keeps path completion for trailing absolute path tokens', () => {
    expect(completionRequestForInput('read /home/d/Desktop/file.md')).toMatchObject({
      method: 'complete.path',
      params: { word: '/home/d/Desktop/file.md' },
      replaceFrom: 5
    })
  })

  it('leaves plain text alone', () => {
    expect(completionRequestForInput('hello there')).toBeNull()
  })
})
