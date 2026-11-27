---
id: javascript-promise-chains
language: javascript
category: async
title: JavaScript Promise chains and rejection recovery
tags: [javascript, promise, promises, queue, async, rejection, catch, then, recovery]
keywords: [promise, queue, rejected, failure, chain, skipped, recovery, asynchronous]
---
# JavaScript Promise chains and rejection recovery

## Semantics

`then(onFulfilled)` returns a new promise. Its fulfillment callback runs only after the input fulfills. When the input rejects and no rejection handler is supplied, the new promise rejects too; the fulfillment callback is skipped.

`catch(onRejected)` also returns a new promise. Returning an ordinary value, including `undefined`, fulfills that derived promise. Throwing or returning a rejected promise keeps the derived chain rejected. Handling a rejection does not change the original promise's state.

## Investigation

For a sequence that stops after one failed task, trace which promise the next task depends on. Distinguish failure reported to the caller from recovery of a longer-lived coordination chain. Recovery should not turn an unsuccessful operation into a reported success.

For ordering, return or await asynchronous work from each callback so the next callback waits for completion. Independent callbacks attached to the same promise do not form a sequence.

## Sources

- [MDN: Promise.then](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise/then)
- [MDN: Promise.catch](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise/catch)
