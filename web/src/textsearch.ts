// Client-side text matching shared by the home page's session search and the model picker:
// every whitespace-separated term must appear in the text, ignoring case.

export function matchesQuery(text: string, query: string): boolean {
  const terms = query.toLocaleLowerCase().split(/\s+/).filter(Boolean);
  if (!terms.length) return true;
  const haystack = text.toLocaleLowerCase();
  return terms.every((term) => haystack.includes(term));
}
