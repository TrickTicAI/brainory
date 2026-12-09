import { afterEach, expect, it, vi } from 'vitest'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryError } from './client'
import { Failure } from './resource'

afterEach(() => vi.restoreAllMocks())

it('allows immediate cursor recovery when successive clock reads cross a millisecond', () => {
  let clock = 1000
  vi.spyOn(Date, 'now').mockImplementation(() => clock++)
  const html = renderToStaticMarkup(<Failure error={new MemoryError('cursor_expired', 410)} retry={() => {}} />)
  expect(html).toContain('Reload authorized view')
  expect(html).not.toContain('disabled')
  expect(html).not.toContain('Retry in')
})

it('keeps a positive retry deadline disabled and visible', () => {
  vi.spyOn(Date, 'now').mockReturnValue(1000)
  const html = renderToStaticMarkup(<Failure error={new MemoryError('rate_limited', 429, undefined, 2)} retry={() => {}} />)
  expect(html).toContain('disabled')
  expect(html).toContain('Retry in 2s')
})
