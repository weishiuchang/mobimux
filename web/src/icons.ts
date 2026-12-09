// Small line icons for buttons, drawn here so they follow the text colour. Each button that
// shows one also carries a title and an aria-label.

const SVG = "http://www.w3.org/2000/svg";

function icon(paths: string[], circles: [number, number, number][] = []): SVGSVGElement {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "ico");
  svg.setAttribute("aria-hidden", "true");
  for (const d of paths) {
    const p = document.createElementNS(SVG, "path");
    p.setAttribute("d", d);
    svg.append(p);
  }
  for (const [cx, cy, r] of circles) {
    const c = document.createElementNS(SVG, "circle");
    c.setAttribute("cx", String(cx));
    c.setAttribute("cy", String(cy));
    c.setAttribute("r", String(r));
    svg.append(c);
  }
  return svg;
}

/** A chevron pointing down: to the latest message. */
export const chevronDownIcon = () => icon(["M5 9l7 7 7-7"]);
/** A chevron pointing up: to the user's previous prompt. */
export const chevronUpIcon = () => icon(["M5 15l7-7 7 7"]);
/** A dot: to the start of the message on screen. */
export const dotIcon = () => icon([], [[12, 12, 4]]);
/** Two chevrons pointing up: to the start of the conversation. */
export const chevronsUpIcon = () => icon(["M5 12l7-7 7 7", "M5 19l7-7 7 7"]);

/** A padlock: lock mobimux. */
export const lockIcon = () => icon(["M6 11h12v10H6z", "M8.5 11V7.5a3.5 3.5 0 0 1 7 0V11", "M12 15v2.5"]);
/** An open padlock: text size and zoom are unlocked. */
export const unlockIcon = () => icon(["M6 11h12v10H6z", "M8.5 11V7.5a3.5 3.5 0 0 1 6.8-1.2", "M12 15v2.5"]);
/** A microphone: speak a prompt. */
export const micIcon = () => icon(["M12 3a3 3 0 0 0 -3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0 -3 -3z", "M5.5 11a6.5 6.5 0 0 0 13 0", "M12 17.5V21", "M8.5 21h7"]);

/** A paper clip: attach a file. */
export const clipIcon = () =>
  icon(["M20 11.5l-7.6 7.6a5 5 0 0 1 -7.1 -7.1l8.1 -8.1a3.3 3.3 0 0 1 4.7 4.7l-8 8a1.7 1.7 0 0 1 -2.4 -2.4l7.3 -7.3"]);

/** A folder with a tab: a folder. */
export const folderIcon = () => icon(["M3 6.5a1.5 1.5 0 0 1 1.5 -1.5h4.2l2 2.2h8.8a1.5 1.5 0 0 1 1.5 1.5v9.8a1.5 1.5 0 0 1 -1.5 1.5h-15a1.5 1.5 0 0 1 -1.5 -1.5z"]);
const FILE = ["M14 3H7a2 2 0 0 0 -2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2 -2V8z", "M14 3v5h5"];
/** A sheet of paper with a folded corner: a file. */
export const fileIcon = () => icon(FILE);
/** A file struck through: follow-ups run on every stop, files changed or not. */
export const anyStopIcon = () => icon([...FILE, "M3.5 3.5l17 17"]);

/** A gear: eight teeth around a hole, for settings and menus. */
export const gearIcon = () => {
  const pt = (r: number, deg: number) => {
    const a = (deg * Math.PI) / 180;
    return `${(12 + r * Math.cos(a)).toFixed(2)} ${(12 + r * Math.sin(a)).toFixed(2)}`;
  };
  const rim = Array.from({ length: 8 }, (_, k) => {
    const c = k * 45;
    return `${pt(7.6, c - 15)} L${pt(10.4, c - 9)} L${pt(10.4, c + 9)} L${pt(7.6, c + 15)}`;
  }).join(" L");
  return icon([`M${rim} Z`, "M15 12a3 3 0 1 0 -6 0a3 3 0 1 0 6 0"]);
};

/** A speaker with sound waves: read a reply aloud. */
export const speakerIcon = () => icon(["M4 9.5h3.5L12 5.5v13l-4.5-4H4z", "M15.5 9a4 4 0 0 1 0 6", "M18 6.5a7.5 7.5 0 0 1 0 11"]);
/** A square: stop. */
export const stopIcon = () => icon(["M7 7h10v10H7z"]);
/** The usual share mark: three dots joined by two lines. */
export const shareIcon = () => icon(["M8.6 10.7l6.8-4M8.6 13.3l6.8 4"], [[18, 5.5, 2.6], [6, 12, 2.6], [18, 18.5, 2.6]]);

/** An aside: a small speech bubble branching off a larger one. */
export const asideIcon = () =>
  icon([
    "M3.5 5.5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2H8.5l-3 2.5v-2.5a2 2 0 0 1-2-2z",
    "M15.5 9.5h3a2 2 0 0 1 2 2v4.5a2 2 0 0 1-2 2v2.5l-3-2.5h-4a2 2 0 0 1-2-2v-1",
  ]);

/** A tag: labels. */
export const tagIcon = () => icon(["M3 12V4h8l10 10 -8 8z"], [[7.5, 8.5, 1.5]]);

/** A pencil: rename. */
export const pencilIcon = () => icon(["M4 20h4L19 9l-4 -4L4 16z"]);

/** A cross: end. */
export const crossIcon = () => icon(["M6 6l12 12M18 6L6 18"]);

/** Three shortening lines and an arrow onward: follow-ups. */
export const followupsIcon = () => icon(["M4 6h16", "M4 12h10", "M4 18h7", "M17 15l3 3-3 3"]);
/** An eye: reviewers. */
export const reviewIcon = () => icon(["M2.5 12s3.5-6.5 9.5-6.5 9.5 6.5 9.5 6.5-3.5 6.5-9.5 6.5S2.5 12 2.5 12z"], [[12, 12, 2.8]]);
/** A chip: the model an agent is using. */
export const modelIcon = () =>
  icon([
    "M7 7h10v10H7z",
    "M9 1v3M15 1v3M9 20v3M15 20v3M1 9h3M1 15h3M20 9h3M20 15h3",
    "M10 10h4v4h-4z",
  ]);

/** A sparkle: AI remediation. */
export const sparkleIcon = () => icon(["M10 5l1.8 4.7L16.5 11.5l-4.7 1.8L10 18l-1.8-4.7L3.5 11.5l4.7-1.8z", "M18 3v5M15.5 5.5h5"]);
/** A line forking off another: git branch. */
export const branchIcon = () => icon(["M6 7v10", "M18 9c0 5-12 3-12 8"], [[6, 5, 2.2], [6, 19, 2.2], [18, 7, 2.2]]);
/** A plus in a box: git add. */
export const addIcon = () => icon(["M4.5 4.5h15v15h-15z", "M12 8.5v7M8.5 12h7"]);
/** A ring on a line: git commit. */
export const commitIcon = () => icon(["M3 12h5.5M15.5 12H21", "M15.5 12a3.5 3.5 0 1 1 -7 0a3.5 3.5 0 1 1 7 0"]);
/** An arrow up to a bar: git push. */
export const pushIcon = () => icon(["M5 4h14", "M12 20V8.5", "M7 13l5-5 5 5"]);
/** A prompt and cursor: a shell command. */
export const shellIcon = () => icon(["M4 7l5 5-5 5", "M12 18h8"]);

/** A laptop: continue on the computer. */
export const laptopIcon = () => icon(["M5 5h14v10H5z", "M2.5 19h19"]);
/** A power symbol: end the session. */
export const powerIcon = () => icon(["M12 3v8", "M7.5 6.5a7 7 0 1 0 9 0"]);
/** A circular arrow: clear the session and start over. */
export const clearIcon = () => icon(["M4.5 12a7.5 7.5 0 1 0 2.2 -5.3", "M4 4v4h4"]);
/** A plus: start a new one. */
export const plusIcon = () => icon(["M12 5v14M5 12h14"]);
/** A push pin: pin a session to the top of the home page. */
export const pinIcon = () => icon(["M9 3h6l-1 6 4 4H6l4-4z", "M12 13v8"]);

/** A box with a lid: archive a session. */
export const archiveIcon = () => icon(["M3 4h18v4H3z", "M5 8v12h14V8", "M10 12h4"]);
/** A magnifying glass: find in the conversation. */
export const searchIcon = () => icon(["M16.5 10.5a6 6 0 1 1 -12 0a6 6 0 1 1 12 0", "M20 20l-5.2 -5.2"]);
/** Two arrows chasing each other round: reload the agent program. */
export const reloadIcon = () => icon(["M20 4v5h-5", "M4 20v-5h5", "M5.6 9a7 7 0 0 1 11.6 -2.6L20 9", "M4 15l2.8 2.6A7 7 0 0 0 18.4 15"]);
/** A bell: notifications on this device. */
export const bellIcon = () => icon(["M6 16V11a6 6 0 0 1 12 0v5l2 2H4z", "M10 20a2 2 0 0 0 4 0"]);
/** A bell struck through: notifications paused or off on this device. */
export const bellOffIcon = () => icon(["M6 16V11a6 6 0 0 1 12 0v5l2 2H4z", "M10 20a2 2 0 0 0 4 0", "M4 4l16 16"]);
