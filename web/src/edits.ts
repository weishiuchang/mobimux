// An edited prompt goes to the agent as a new message that says what it replaces, so the agent
// answers it rather than pointing out that the user sent much the same thing twice (the earlier one
// stays in its conversation, often answered already). The chat shows only the new text, marked.

const MARK = "[Edited message] It replaces my earlier message, which began: ";
const ASK = "Answer this version, even if you answered that one.";
/** How much of the earlier message the note quotes. */
const QUOTE = 100;

/** The start of a message, on one line, as the note quotes it. */
export function quoteOf(text: string): string {
  const one = text.replace(/\s+/g, " ").trim();
  return one.length > QUOTE ? `${one.slice(0, QUOTE - 1)}…` : one;
}

/** `text` with the note that it replaces the message starting `quote`. */
export function asEdit(quote: string, text: string): string {
  return `${MARK}${quote}\n${ASK}\n\n${text}`;
}

/** A sent prompt's own text, and the quote of the message it replaced when it was an edit. */
export function splitEdit(prompt: string): { text: string; replaces: string | null } {
  if (!prompt.startsWith(MARK)) return { text: prompt, replaces: null };
  const end = prompt.indexOf(`\n${ASK}\n\n`);
  if (end < 0) return { text: prompt, replaces: null };
  return { text: prompt.slice(end + ASK.length + 3), replaces: prompt.slice(MARK.length, end) };
}
