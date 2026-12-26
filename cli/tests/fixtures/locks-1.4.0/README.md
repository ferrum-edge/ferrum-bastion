# Locks written by the published 1.4.0

`<suite>.lock` is the unchanged output of `ferrum-bastion lock` of the released program
(`ferrum-bastion-macos-aarch64-1.4.0.tar.gz`, sha256
`e40ca5f995e764185312b88b87993c0c8b404f494ef407c2f9f9cbd6eafb422d`) for a stack on each suite that
release knows: `cli/tests/fixtures/local-compose` (2026.12.0) and `examples/local-compose` (2026.12.1).

The test `locks_written_by_1_4_0_stay_current` (`cli/src/lock.rs`) compares their
suite, products, third-party images and `suiteCatalogSha256` with the lock computed today. They are
records: never regenerate them. When the test fails, a catalog change would make customers run
`lock` again although their suite did not change. Put the change into a new suite instead (ADR-0012).
