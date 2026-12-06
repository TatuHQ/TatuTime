import assert from 'node:assert/strict';
import test from 'node:test';

import { queryString, seg } from '../web/js/api.js';

test('seg encodes every dynamic path segment (#579)', () => {
  assert.equal(seg('a/b c'), 'a%2Fb%20c');
  assert.equal(seg('550e8400-e29b-41d4-a716-446655440000'),
    '550e8400-e29b-41d4-a716-446655440000');
  // encodeURIComponent leaves the RFC 3986 sub-delims literal, but encodes
  // fragment/query delimiters that would otherwise split a path.
  assert.equal(seg("a'b(c)!*~d"), "a'b(c)!*~d");
  assert.equal(seg('a#b?c'), 'a%23b%3Fc');
  assert.equal(seg('100% done'), '100%25%20done');
});

// Path segments use %20 (encodeURIComponent); query values use the URLSearchParams
// form encoding, where a space is '+'. That difference is intentional.
test('queryString drops null/undefined and repeats arrays (#579)', () => {
  assert.equal(queryString({ from: '2026-01-01', to: null, group: undefined }),
    'from=2026-01-01');
  assert.equal(queryString({ empty: '' }), 'empty=');
  assert.equal(queryString({ tag: ['a b', 'c'] }), 'tag=a+b&tag=c');
});
