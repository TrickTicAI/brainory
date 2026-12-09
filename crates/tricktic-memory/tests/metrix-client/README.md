# Pinned Metrix memory client (read-only test input)

Unmodified copy of the installed Metrix memory client from
`metrix-live/scripts/memory/` at Metrix commit `14813b44b`, including the
`metrix-mem` command and the local file sync hook. The EX-07/08 front-door
tests drive this exact code against a disposable serving process.
`SHA256SUMS` pins every file; the test refuses a copy that does not match.
Do not edit these files. Refresh only by recopying from a Metrix commit and
updating the pin.
