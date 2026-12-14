# Manual Testing Guide

This directory contains step-by-step instructions for manually testing Jottery features. The automated suites (see [TESTING.md](../../TESTING.md)) cover most behaviour; these guides are for what they can't reach:

- Verifying UI/UX flows work as expected
- Testing edge cases that are difficult to automate
- Validating multi-device sync scenarios
- Confirming the clients (web, iOS, TUI) behave the same way

## Directory Structure

```
docs/manual-testing/
├── README.md                    # This file
├── TEMPLATE.md                  # Template for new test documents
├── inbox.md                     # Inbox API submissions and review
└── sync/
    └── conflict-resolution.md   # Sync conflict detection and resolution
```

## How to Use These Guides

Each testing document follows a consistent format:

1. **Prerequisites** - What you need before starting
2. **Setup** - How to prepare the test environment
3. **Test Scenarios** - Step-by-step test cases
4. **Expected Results** - What should happen
5. **Cleanup** - How to reset after testing

## Test Environment Options

### Local Development

From the repository root, after `npm ci` in the root and in `admin/`:

```bash
# Web client (5173), dashboard and portal (5174) and sync server (3030) together
npm run dev:all
```

Or one at a time:

```bash
npm run dev                                   # web client
(cd server && cargo run --bin jottery-server) # sync server
(cd tui && cargo run --bin jottery)           # TUI
```

### With Docker

```bash
docker compose up -d
```

## Feature Test Documents

| Feature | Document | Components |
|---------|----------|------------|
| Inbox API | [inbox.md](inbox.md) | Server, Web, TUI |
| Sync Conflict Resolution | [sync/conflict-resolution.md](sync/conflict-resolution.md) | Server, Web, TUI |

## Contributing New Tests

When adding manual tests for a new feature:

1. Copy `TEMPLATE.md` to the appropriate subdirectory
2. Follow the established format
3. Include screenshots or diagrams where helpful
4. Test on every client the feature exists in (web, iOS, TUI)
5. Document any known issues or limitations

## Related Documentation

- [TESTING.md](../../TESTING.md) - Automated test documentation
- [sync-protocol.md](../sync-protocol.md) - Sync protocol reference
- [README.md](../../README.md) - Project overview
