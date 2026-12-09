import type { Versioned } from '../settings/operations'
export interface Configuration {
  enabled: boolean
  backup_kind: 'database' | 'full'
  interval_seconds: number
  retention_count: number
  verify_restore: boolean
  nextcloud: {
    kind: 'nextcloud_webdav'
    base_url: string
    username: string
    backup_path: string
    credential_secret_ref: string
    enabled: boolean
  } | null
}
export interface Backup {
  id: string
  backup_kind: string
  status: string
  started_at: string
  finished_at?: string | null
  byte_count?: number | null
  restore_verified_at?: string | null
  archive_digest?: string
  verified_archive_digest?: string
  retained_until?: string
  stages?: { stage: string; status: string; attempt: number }[]
}
export interface BackupConfig extends Versioned {
  configuration: Configuration
  recovery_scope?: 'memory_only' | 'whole_hub'
  latest_backup?: Backup | null
  latest_connection_check?: { status: string; checked_at: string; code?: string | null }
}
export function validConfiguration(c: Configuration): boolean {
  if (
    !c ||
    typeof c.enabled !== 'boolean' ||
    !['database', 'full'].includes(c.backup_kind) ||
    !Number.isInteger(c.interval_seconds) ||
    c.interval_seconds < 3600 ||
    c.interval_seconds > 604800 ||
    !Number.isInteger(c.retention_count) ||
    c.retention_count < 1 ||
    c.retention_count > 365 ||
    typeof c.verify_restore !== 'boolean'
  )
    return false
  if (!c.nextcloud) return true
  const n = c.nextcloud
  try {
    const u = new URL(n.base_url)
    return (
      n.kind === 'nextcloud_webdav' &&
      u.protocol === 'https:' &&
      !u.username &&
      !u.password &&
      !u.search &&
      !u.hash &&
      typeof n.enabled === 'boolean' &&
      n.username.length > 0 &&
      n.backup_path.length > 0 &&
      !n.backup_path.split('/').includes('..') &&
      /^[a-zA-Z0-9_-]{1,128}$/.test(n.credential_secret_ref)
    )
  } catch {
    return false
  }
}
export function restoreLabel(b: Backup) {
  return b.restore_verified_at && b.archive_digest && b.archive_digest === b.verified_archive_digest
    ? `Restore verified for this archive at ${b.restore_verified_at}`
    : 'Restore not verified for these archive bytes'
}
