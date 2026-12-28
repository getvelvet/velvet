// A small tokenizer (comments, strings, regex literals) followed by a deny-list of ES2015+
// syntax. It checks syntax only; runtime APIs are feature-detected in the shell.
export function es5Violations(source) {
  const out = [];
  const banned = new Set(["let", "const", "class", "extends", "super", "async", "await", "yield", "import", "export", "of"]);
  const regexAfterWord = new Set(["return", "typeof", "instanceof", "in", "of", "new", "delete", "void", "throw", "case", "do", "else"]);
  let i = 0;
  let line = 1;
  let prev = ""; // last significant token
  const n = source.length;
  const flag = (what) => out.push(what + " (line " + line + ")");
  while (i < n) {
    const c = source[i];
    if (c === "\n") { line++; i++; continue; }
    if (c === " " || c === "\t" || c === "\r") { i++; continue; }
    if (c === "/" && source[i + 1] === "/") {
      while (i < n && source[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && source[i + 1] === "*") {
      const end = source.indexOf("*/", i + 2);
      const stop = end < 0 ? n : end + 2;
      for (; i < stop; i++) if (source[i] === "\n") line++;
      continue;
    }
    if (c === '"' || c === "'") {
      i++;
      while (i < n && source[i] !== c) {
        if (source[i] === "\\") i++;
        if (source[i] === "\n") line++;
        i++;
      }
      i++;
      prev = "str";
      continue;
    }
    if (c === "`") {
      flag("template literal");
      i++;
      while (i < n && source[i] !== "`") {
        if (source[i] === "\\") i++;
        if (source[i] === "\n") line++;
        i++;
      }
      i++;
      prev = "str";
      continue;
    }
    if (c === "/") {
      const valueBefore = prev === "str" || prev === "num" || prev === ")" || prev === "]" || prev === "}" ||
        (/^[A-Za-z_$]/.test(prev) && !regexAfterWord.has(prev));
      if (!valueBefore) {
        i++;
        let inClass = false;
        while (i < n && (inClass || source[i] !== "/")) {
          if (source[i] === "\\") i++;
          else if (source[i] === "[") inClass = true;
          else if (source[i] === "]") inClass = false;
          i++;
        }
        i++;
        const flagsStart = i;
        while (i < n && /[a-z]/.test(source[i])) i++;
        if (/[suy]/.test(source.slice(flagsStart, i))) flag("ES2015+ regex flag");
        prev = "str";
        continue;
      }
    }
    if (/[A-Za-z_$]/.test(c)) {
      let j = i + 1;
      while (j < n && /[A-Za-z0-9_$]/.test(source[j])) j++;
      const word = source.slice(i, j);
      let k = j;
      while (k < n && /\s/.test(source[k])) k++;
      const isProperty = prev === "." || (source[k] === ":" && prev !== "?" && prev !== "case");
      if (banned.has(word) && !isProperty) flag("`" + word + "`");
      if (word === "catch" && prev !== "." && source[k] === "{") flag("optional catch binding");
      prev = word;
      i = j;
      continue;
    }
    if (/[0-9]/.test(c)) {
      let j = i + 1;
      while (j < n && /[0-9A-Za-z_.]/.test(source[j])) j++;
      const num = source.slice(i, j);
      if (/^0[bBoO]/.test(num) || /_/.test(num) || /n$/.test(num)) flag("ES2015+ numeric literal " + num);
      prev = "num";
      i = j;
      continue;
    }
    const three = source.slice(i, i + 3);
    const two = source.slice(i, i + 2);
    if (three === "...") { flag("spread / rest `...`"); prev = "..."; i += 3; continue; }
    if (two === "=>") { flag("arrow function"); prev = "=>"; i += 2; continue; }
    if (two === "??") { flag("nullish coalescing `??`"); prev = "??"; i += 2; continue; }
    if (two === "?." && !/[0-9]/.test(source[i + 2] || "")) { flag("optional chaining `?.`"); prev = "?."; i += 2; continue; }
    if (two === "**") { flag("exponent operator `**`"); prev = "**"; i += 2; continue; }
    prev = c;
    i++;
  }
  return out;
}
