// Real Node-API + runtime-descriptor test. No consumer checkout is modified and
// no CLI or daemon is started. Run via the ignored Rust integration test.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { createRequire } from 'node:module';

const require = createRequire(process.env.ATOMIC_REVIEW_NODE_PACKAGE);
const protobuf = require('protobufjs');
require('protobufjs/ext/descriptor');
const addon = { exports: {} };
process.dlopen(addon, process.env.ATOMIC_REVIEW_NODE_ADDON);
const native = addon.exports;
const root = protobuf.Root.fromDescriptor(native.descriptor()).resolveAll();
const review = root.lookupService('atomic.ReviewService');
assert.deepEqual(Object.keys(review.methods).sort(), [
  'ApproveReview', 'CancelReviewJob', 'FindSourceReviews', 'GenerateReview', 'GetReview',
  'InspectReviews', 'OpenReview', 'PrepareSourceReview', 'RenderReview',
].sort());

async function call(service, method, input) {
  const operation = root.lookupService(`atomic.${service}`).methods[method].resolve();
  const codec = operation.resolvedRequestType;
  assert.equal(codec.verify(input), null);
  const bytes = await native.call(`/atomic.${service}/${method}`, codec.encode(input).finish());
  return operation.resolvedResponseType.decode(bytes);
}

const { repository } = await call('DaemonService', 'ResolveRepository', { path: process.env.ATOMIC_REVIEW_TEST_ROOT });
const report = await call('ReviewService', 'GenerateReview', { repository, view: process.env.ATOMIC_REVIEW_TEST_VIEW });
assert.equal(report.report.schema, 'atomic.review.report.v1');
const prepared = await call('ReviewService', 'PrepareSourceReview', { repository, sourceIntent: process.env.ATOMIC_REVIEW_TEST_SOURCE });
assert.equal(prepared.subject.schema, 'atomic.review.subject.v1');
assert.match(prepared.markdown, /::review-card\{/);
// The authority-bearing subject is forwarded as the original protobuf bytes,
// never parsed/stringified through JavaScript numbers.
const request = { repository, meta: { requestId: randomUUID() }, subject: prepared.subject };
const opened = await call('ReviewService', 'OpenReview', request);
const repeated = await call('ReviewService', 'OpenReview', request);
assert.equal(repeated.meta.replayed, true);
assert.deepEqual(opened.review.payload, repeated.review.payload);
const id = JSON.parse(Buffer.from(opened.review.payload).toString('utf8')).intent;
const detail = await call('ReviewService', 'GetReview', { repository, reviewIntent: id });
assert.equal(detail.subjectRef, prepared.subjectRef);
assert.ok(detail.sourceHash);
const lookup = await call('ReviewService', 'FindSourceReviews', {
  repository, sourceIntent: process.env.ATOMIC_REVIEW_TEST_SOURCE,
});
assert.equal(lookup.reviews.schema, 'atomic.review.lookup.v1');
assert.equal(JSON.parse(Buffer.from(lookup.reviews.payload).toString('utf8'))[0].intent, id);
const html = await call('ReviewService', 'RenderReview', {
  repository, selection: { view: process.env.ATOMIC_REVIEW_TEST_VIEW }, format: 2,
});
assert.match(html.mediaType, /^text\/html/);
assert.match(html.content, /review-data/);
const inventory = await call('ReviewService', 'InspectReviews', { repository });
assert.equal(inventory.inventory.schema, 'atomic.review.inventory.v1');
await assert.rejects(call('ReviewService', 'ApproveReview', {
  repository, meta: { requestId: randomUUID() }, reviewIntent: id,
  identity: 'not-selected-by-a-human', expectedSubject: detail.subjectRef,
  expectedReviewSourceHash: detail.sourceHash, confirm: false,
}), /explicit human confirmation/);
await assert.rejects(call('ReviewService', 'CancelReviewJob', {
  repository, meta: { requestId: randomUUID() }, jobId: 'not-a-uuid',
}), /job_id must be a UUID/);
console.log('Node descriptor review generation/render/prepare/open/get/inspect and approval/cancel fences: PASS');
