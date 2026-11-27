---
id: nodejs-file-concurrency
language: javascript
category: filesystem
title: Node.js concurrent file updates and lost data
tags: [nodejs, filesystem, concurrent, race, writeFile, serialization, json, data-loss]
keywords: [concurrent, writes, lost, records, file, storage, race, read-modify-write, overwrite]
---
# Node.js concurrent file updates and lost data

## Documented behavior

Node.js filesystem promise operations run asynchronously and do not automatically coordinate modifications of shared files. Overlapping modifications can corrupt data. Wait for an operation on a file to settle before starting a conflicting one; `writeFile` may perform multiple underlying writes.

## Derived investigation guidance

For a read-modify-write operation, reason about the entire interval from observing existing data to publishing its replacement. Two operations can independently observe the same old contents and produce conflicting replacements even when their final writes occur in order. Check whether coordination covers the read as well as the update.

A temporary-file replacement helps avoid publishing a partially written document. It does not by itself merge concurrent updates or coordinate independent writers. An in-memory ordering mechanism also needs every participating operation to share that mechanism; it does not provide cross-process exclusion.

## Source

The first section summarizes the documentation; the investigation section applies its concurrency warning to composite updates.

- [Node.js filesystem promises](https://nodejs.org/api/fs.html#promises-api)
- [Node.js fsPromises.writeFile](https://nodejs.org/api/fs.html#fspromiseswritefilefile-data-options)
