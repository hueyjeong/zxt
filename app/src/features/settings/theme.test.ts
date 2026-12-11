// @vitest-environment jsdom
import { expect, it } from "vitest";
import { applyTheme, parseJsonc, themeFromJson, themeList, themeStyle, ZXT_DARK, ZXT_LIGHT } from "./theme";

const vscode = `\uFEFF{
  // VS Code 색 테마
  "name": "Fixture Light",
  "type": "light",
  "colors": {
    "editor.background": "#fdf6e3", /* 편집기 */
    "editor.foreground": "#657b83",
    "focusBorder": "#2aa198",
    "terminal.background": "#fffbf0",
    "terminal.foreground": "#586e75",
    "terminalCursor.foreground": "#d33682",
    "terminal.ansiBlack": "#073642", "terminal.ansiRed": "#dc322f", "terminal.ansiGreen": "#859900", "terminal.ansiYellow": "#b58900",
    "terminal.ansiBlue": "#268bd2", "terminal.ansiMagenta": "#d33682", "terminal.ansiCyan": "#2aa198", "terminal.ansiWhite": "#eee8d5",
    "terminal.ansiBrightBlack": "#002b36", "terminal.ansiBrightRed": "#cb4b16", "terminal.ansiBrightGreen": "#586e75",
    "terminal.ansiBrightYellow": "#657b83", "terminal.ansiBrightBlue": "#839496", "terminal.ansiBrightMagenta": "#6c71c4",
    "terminal.ansiBrightCyan": "#93a1a1", "terminal.ansiBrightWhite": "#fdf6e3",
    "sideBar.background": "not-a-color",
  },
  "tokenColors": [],
}`;

it("VS Code 테마의 터미널 16색과 배경·글자·커서를 옮기고 없거나 잘못된 값은 같은 종류의 내장 값을 쓴다", () => {
  const theme = themeFromJson(parseJsonc(vscode), "fixture.json");
  expect(theme).toMatchObject({ id: "fixture.json", name: "Fixture Light", type: "light" });
  expect(theme.terminal).toMatchObject({
    background: "#fffbf0", foreground: "#586e75", cursor: "#d33682", selectionBackground: ZXT_LIGHT.terminal.selectionBackground,
    black: "#073642", red: "#dc322f", green: "#859900", yellow: "#b58900", blue: "#268bd2", magenta: "#d33682", cyan: "#2aa198", white: "#eee8d5",
    brightBlack: "#002b36", brightRed: "#cb4b16", brightGreen: "#586e75", brightYellow: "#657b83",
    brightBlue: "#839496", brightMagenta: "#6c71c4", brightCyan: "#93a1a1", brightWhite: "#fdf6e3",
  });
  expect(theme.ui).toMatchObject({ "bg-app": "#fdf6e3", text: "#657b83", accent: "#2aa198", "bg-panel": ZXT_LIGHT.ui["bg-panel"] });
  expect(theme.editor["editor.background"]).toBe("#fdf6e3");
  // ZXT 형식은 ui·terminal 키를 그대로 쓴다.
  expect(themeFromJson({ ui: { "bg-app": "#000000" }, terminal: { red: "#ff0000" } }, "z.json")).toMatchObject({
    name: "z.json", type: "dark", ui: { "bg-app": "#000000", text: ZXT_DARK.ui.text }, terminal: { red: "#ff0000", blue: ZXT_DARK.terminal.blue },
  });
});

it("주석·끝 쉼표·BOM이 있는 JSON을 읽고 문자열 안의 같은 글자는 그대로 둔다", () => {
  expect(parseJsonc(`\uFEFF{ "a": "x // y, }", /* b */ "c": [1, 2, ], // 끝
  }`)).toEqual({ a: "x // y, }", c: [1, 2] });
  expect(parseJsonc(`{"q": "\\"/*", "r": 1,}`)).toEqual({ q: "\"/*", r: 1 });
  const { themes, errors } = themeList([{ file: "ok.json", text: vscode }, { file: "bad.json", text: "{" }, { file: "big.json", error: "1 MiB 초과" }]);
  expect(themes.map(t => t.id)).toEqual(["zxt-dark", "zxt-light", "ok.json"]);
  expect(errors).toHaveLength(2);
  expect(errors[1]).toBe("big.json: 1 MiB 초과");
  expect(themeList([{ file: "dup.json", text: '{"name": "ZXT Dark"}' }]).themes[2].name).toBe("ZXT Dark (dup.json)");
});

it("적용 함수가 --bg-app을 포함한 CSS 변수와 color-scheme을 낸다", () => {
  const { variables, colorScheme } = themeStyle(ZXT_LIGHT);
  expect(colorScheme).toBe("light");
  expect(variables).toMatchObject({ "--bg-app": "#f7f9f8", "--text": "#1c2622", "--accent-soft": "#138a6324" });
  const root = document.createElement("div");
  applyTheme(ZXT_LIGHT, root);
  expect(root.style.getPropertyValue("--bg-app")).toBe("#f7f9f8");
  expect(root.style.colorScheme).toBe("light");
});
