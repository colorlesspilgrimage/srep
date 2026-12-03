# User guide

srep is a single-user, self-hosted flashcard app. You sign in with a passkey or security key; there are no passwords.

## First run

1. Start the server and open it in a browser. It redirects to **Setup**.
2. Enter the setup token printed by the server, name your first passkey, and create it.
3. Save the 10 recovery codes shown once on the next screen. Each works one time.

If you are locked out and have host access, run `srep reset-auth --yes`. It prints a fresh setup token.

## Screens

- **Decks** lists your deck tree with new, learning and due counts. A parent deck's numbers include its subdecks. Counts respect the daily limits and the study-day rollover. **Study** on a row studies that deck.
- **Study** shows one card at a time. Reveal it, then rate it Again, Hard, Good or Easy; the label shows the next interval. Undo, Suspend and Edit are under the card. Keyboard shortcuts match the on-screen labels. Press Ctrl+K or `:` on this screen for the study commands.
- **Browse** searches cards. Examples: `deck:Spanish tag:verbs is:due prop:lapses>3`. Select rows to add or remove a tag, move cards to a deck, suspend, unsuspend or delete.
- **Stats** shows today's reviews, streaks, retention against your target, a review heatmap, a due forecast, card distribution and the FSRS optimizer preview. With no review history yet it explains that instead of drawing empty charts.
- **Settings** holds appearance (three themes), the study day (timezone and rollover hour), Security, Data and Pair app.

## Command palette

Press Ctrl+K (Cmd+K on a Mac) or use the **Search** button in the top bar. Type to filter. Commands:

- go to Decks, Study, Browse, Stats or Settings
- switch theme
- study a specific deck (fuzzy match on the deck path)
- search cards for the text you typed
- log out

On the Study screen Ctrl+K opens the study commands instead; Cmd+K and the button still open the palette.

## Settings → Data

- **Export** the whole library or one deck as an srep archive (lossless, with review history and media), an Anki package, CSV, TSV or plain text.
- **Import** an srep archive, an Anki `.apkg`, or a CSV/TSV file. Every import shows a dry-run report first (what would be added, skipped or warned about); nothing changes until you apply it.
- **Backup and restore** are CLI-only: `srep backup --out backup.zip` and `srep restore --from backup.zip --yes`. Postgres backups use the database's own tools. See [import-export.md](./import-export.md).

## Settings → Security

- Add more passkeys or security keys, rename them, or revoke them. The last credential cannot be revoked.
- **Regenerate recovery codes** replaces the whole set. The new codes appear once; copy or download them before confirming.
- **Log out** or **Log out everywhere**.

## Settings → Pair app

Connect the iOS companion with a one-time QR or pairing code. See [ios-pairing.md](./ios-pairing.md).
