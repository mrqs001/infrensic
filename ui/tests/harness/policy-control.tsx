// The negative control of tests/libraries.spec.ts: this page does, on purpose, the two things
// the server's policy refuses a library, so that the test knows its recorder hears them. A
// recorder that heard nothing here would prove nothing where it hears nothing elsewhere.

const probe = document.getElementById("probe")!;

// 1. A <style> element made by a script: style-src-elem.
const sheet = document.createElement("style");
sheet.textContent = "#probe { outline-style: dashed; }";
document.head.appendChild(sheet);

// 2. A style attribute set as text: style-src-attr.
probe.setAttribute("style", "outline-style: dotted");

document.body.dataset.ready = "control";

export {};
