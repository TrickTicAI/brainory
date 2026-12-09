-- EX-33: a Codex subscription login is the account's credential for
-- provider 'codex-subscription'. Unlike a key it renews itself, and the
-- provider can end it. Both are recorded on the same account credential row.
ALTER TABLE memory_provider_account_credentials
 -- Set when Codex renewed the login and the sealed copy was swapped in place.
 ADD COLUMN login_renewed_at timestamptz,
 -- Set when the provider refused the login; cleared by signing in again.
 ADD COLUMN login_lost_at timestamptz;
