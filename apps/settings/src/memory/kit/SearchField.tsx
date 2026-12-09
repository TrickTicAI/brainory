import { useRef, type InputHTMLAttributes, type KeyboardEvent } from 'react'
import { CloseIcon, SearchIcon } from '../../icons'
import './kit.css'

type InputProps = Omit<InputHTMLAttributes<HTMLInputElement>, 'value' | 'onChange' | 'type' | 'className' | 'size'>

/**
 * The search box the memory screens use, in the ADE's look (example-project
 * apps/web/src/workspace-kit/SearchField.tsx at 5725c08e1): a search icon, the
 * value, and a clear (×) whenever there is text. Esc clears the text first;
 * with nothing to clear it goes to the owner's `onKeyDown`. The ADE's key
 * hint, trailing slot and short placeholder are not used by these screens and
 * were left out.
 */
export function SearchField({ value, onValue, className, clearLabel = 'Clear the search', onKeyDown, ...input }: InputProps & {
  value: string
  onValue: (value: string) => void
  className?: string
  clearLabel?: string
}) {
  const own = useRef<HTMLInputElement>(null)
  const keyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'Escape' && value) {
      event.preventDefault()
      event.stopPropagation()
      onValue('')
      return
    }
    onKeyDown?.(event)
  }
  return (
    <label className={`search-field${className ? ` ${className}` : ''}`} data-empty={value ? undefined : ''}>
      <span className="search-field-icon"><SearchIcon size={13} /></span>
      <input {...input} ref={own} type="search" value={value} onChange={event => onValue(event.target.value)} onKeyDown={keyDown} />
      {value && (
        <button type="button" className="search-field-clear" aria-label={clearLabel} title={clearLabel}
          onPointerDown={event => event.preventDefault()}
          onClick={() => { onValue(''); own.current?.focus() }}>
          <CloseIcon size={12} />
        </button>
      )}
    </label>
  )
}
