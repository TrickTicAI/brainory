import { useState, type FormEvent, type ReactNode } from 'react'
import { ApiError, type SettingsApi } from '../api/client'
import type { Session } from '../api/types'
import { BrandMark } from '../icons'
import { Notice } from '../kit'
import { errorWords } from '../words'

export function GateFrame({ title, lead, children, foot }: { title: string; lead: string; children: ReactNode; foot?: ReactNode }) {
  return <main className="settings-page gate">
    <div className="st-gate">
      <div className="st-gate-card">
        <section className="st-card st-gate-panel">
          <div className="st-gate-head">
            <span className="st-brand st-brand-img" aria-hidden="true"><BrandMark size={44} /></span>
            <h1>{title}</h1><p>{lead}</p>
          </div>
          {children}
        </section>
        {foot && <div className="st-gate-foot">{foot}</div>}
      </div>
    </div>
  </main>
}

/** A labelled field with its hint read out as a description, not as part of the name. */
function Field({ id, label, hint, children }: {
  id: string; label: string; hint?: string; children: (props: { id: string; 'aria-describedby'?: string }) => ReactNode
}) {
  return <div className="st-field-wide">
    <label htmlFor={id}>{label}</label>
    {children({ id, 'aria-describedby': hint ? `${id}-hint` : undefined })}
    {hint && <span id={`${id}-hint`}>{hint}</span>}
  </div>
}

const NEW_CODE = 'For a new one, run "memory-service first-run" again on the computer where Memory is installed.'

/**
 * The first visit: the one-time code memory printed at install, and a new
 * password. On a new install (`guide`) this is the first step of the
 * first-run guide, and nothing here assumes an agent did the install.
 */
export function SetupPage({ api, onSession, foot, guide = false }: {
  api: SettingsApi; onSession: (session: Session) => void; foot?: ReactNode; guide?: boolean
}) {
  const [code, setCode] = useState('')
  const [password, setPassword] = useState('')
  const [again, setAgain] = useState('')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string>()

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!code.trim()) return setProblem('Enter the setup code first. Memory printed it when it was installed.')
    if (password.length < 12) return setProblem('Use at least 12 characters for the password.')
    if (password !== again) return setProblem('The two passwords are not the same. Type the password again in both boxes.')
    setBusy(true)
    setProblem(undefined)
    try { onSession(await api.setUp(code.trim(), password)) } catch (error) {
      setProblem(guide && error instanceof ApiError && error.code === 'setup_refused'
        ? `That setup code did not work. It may be mistyped, used already or more than 30 minutes old. ${NEW_CODE}`
        : errorWords(error))
    } finally { setBusy(false) }
  }

  return <GateFrame title={guide ? 'Set up Memory' : 'Set your password'}
    lead={guide ? 'Step 1 of 6: choose the password you will sign in with.' : 'One time only, before you can open Memory.'} foot={foot}>
    <form className="st-form" onSubmit={submit} noValidate>
      <Field id="setup-code" label="Setup code"
        hint={`Memory printed this code when it was installed. It works once. ${guide ? NEW_CODE : 'If you do not have it, ask your agent for a new one.'}`}>
        {props => <input type="text" name="setup-code" autoComplete="one-time-code" autoCapitalize="characters" spellCheck={false} value={code} onChange={event => setCode(event.target.value)} {...props} />}
      </Field>
      <Field id="new-password" label="New password" hint="At least 12 characters.">
        {props => <input type="password" name="new-password" autoComplete="new-password" value={password} onChange={event => setPassword(event.target.value)} {...props} />}
      </Field>
      <Field id="new-password-again" label="New password again">
        {props => <input type="password" name="new-password-again" autoComplete="new-password" value={again} onChange={event => setAgain(event.target.value)} {...props} />}
      </Field>
      {problem && <Notice tone="bad" role="alert">{problem}</Notice>}
      <button type="submit" className="st-btn primary" disabled={busy}>{busy ? 'Saving…' : guide ? 'Set password and continue' : 'Set password and open settings'}</button>
      {guide && <p className="st-hint">Then: a database check, how you reach Memory, an account, the models and your coding agent. You can stop after any step and continue later.</p>}
    </form>
  </GateFrame>
}

export function SignInPage({ api, onSession, note, foot }: {
  api: SettingsApi; onSession: (session: Session) => void
  /** Why the owner is here again: "You signed out." or "You were signed out." */
  note?: string; foot?: ReactNode
}) {
  const [password, setPassword] = useState('')
  const [shown, setShown] = useState(false)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string>()

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!password) return setProblem('Enter your password first.')
    setBusy(true)
    setProblem(undefined)
    try { onSession(await api.signIn(password)) } catch (error) {
      setProblem(error instanceof ApiError && error.code === 'invalid_credentials'
        ? 'That password is not right. Try again. If you have forgotten it, ask your agent to reset it with a new setup code.'
        : errorWords(error))
      setPassword('')
    } finally { setBusy(false) }
  }

  return <GateFrame title="Memory" lead="Sign in to see what your agents remember and choose the models memory uses." foot={foot}>
    <form className="st-form" onSubmit={submit} noValidate>
      {note && !problem && <Notice tone="info" role="status">{note}</Notice>}
      <Field id="password" label="Password">
        {props => <span className="st-reveal">
          <input type={shown ? 'text' : 'password'} name="password" autoComplete="current-password" autoFocus value={password} onChange={event => setPassword(event.target.value)} {...props} />
          <button type="button" className="st-reveal-btn" aria-pressed={shown} onClick={() => setShown(value => !value)}>{shown ? 'Hide' : 'Show'}</button>
        </span>}
      </Field>
      {problem && <Notice tone="bad" role="alert">{problem}</Notice>}
      <button type="submit" className="st-btn primary" disabled={busy}>{busy ? 'Signing in…' : 'Sign in'}</button>
    </form>
  </GateFrame>
}
