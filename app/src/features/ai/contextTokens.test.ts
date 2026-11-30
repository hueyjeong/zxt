import { expect, it } from "vitest";
import { formatTokens, parseWindow } from "./contextTokens";

it.each([
  [999, 8192, "999/8K"],
  [7000, 8192, "6.8K/8K"],
  [12345, 128000, "12.3K/128K"],
  [102400, 131072, "100K/128K"],
  [900000, 1048576, "879K/1M"],
  [1050000, 2000000, "1.05M/2M"],
  [1250, 128000, "1.3K/128K"],
  [100500, 128000, "101K/128K"],
  [1005000, 2000000, "1.01M/2M"],
  [1024, 8192, "1K/8K"],
  [1000000, 2000000, "1M/2M"],
])("사용량 %i와 윈도우 %i를 %s로 표시한다", (used, window, expected) => {
  expect(formatTokens(used, window)).toBe(expected);
});

it.each([
  ["1", 1], ["8192", 8192], ["128K", 128000], ["1M", 1000000], [" 8k ", 8000], ["100M", 100000000],
])("윈도우 입력 %s를 정수 %i로 읽는다", (text, expected) => {
  expect(parseWindow(text)).toBe(expected);
});

it.each(["", "0", "-1", "1.2K", "1e5", "8KiB", "1 000", "100000001", "101M"])("잘못된 윈도우 입력 %s를 거른다", text => {
  expect(parseWindow(text)).toBeNull();
});
