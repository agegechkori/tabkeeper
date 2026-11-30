import { describe, expect, it } from 'vitest';
import { domainsOf, normalizeUrl } from '@/utils/filter';
import { fuzzyFind, fuzzyScore } from '@/utils/fuzzy';

describe('addresses and domains for the settings page', () => {
  // As tabkeeper's urls.rs tests.
  it('writes an address as tabkeeper does', () => {
    expect(normalizeUrl('https://Example.com/a?utm_source=x&id=5&fbclid=abc#top')).toBe('https://example.com/a?id=5');
    expect(normalizeUrl('https://example.com/a?utm_medium=y')).toBe('https://example.com/a');
    expect(normalizeUrl('https://example.com/search?q=a+b&page=2')).toBe('https://example.com/search?q=a+b&page=2');
    expect(normalizeUrl('https://example.com/?')).toBe('https://example.com/');
    expect(normalizeUrl('chrome://settings')).toBeUndefined();
    expect(normalizeUrl('not a url')).toBeUndefined();
  });

  it('offers a domain and the domains above it', () => {
    expect(domainsOf('mail.google.com')).toEqual(['mail.google.com', 'google.com']);
    expect(domainsOf('localhost')).toEqual(['localhost']);
    expect(domainsOf('127.0.0.1')).toEqual(['127.0.0.1']);
    expect(domainsOf('example.com.')).toEqual(['example.com']);
    expect(domainsOf('[::1]')).toEqual([]);
  });
});

describe('fuzzy finding', () => {
  it('matches characters in order, and ranks close and early matches first', () => {
    expect(fuzzyScore('gml', 'gmail.com')).toBeDefined();
    expect(fuzzyScore('lmg', 'gmail.com')).toBeUndefined();
    const found = fuzzyFind('wiki', ['en.wikipedia.org', 'news.example.com/wiki-like', 'w.i.k.i.example'], (s) => s, 3);
    expect(found[0]).toBe('en.wikipedia.org');
    expect(found).toContain('w.i.k.i.example');
    expect(fuzzyFind('zzz', ['a', 'b'], (s) => s, 3)).toEqual([]);
  });
});
