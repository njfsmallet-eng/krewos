
  /* ---- terminal: multi-tab interactive PTY emulator & live shell_exec activity drawer ---- */

  function terminalDialog() {
    return $("[data-terminal-dialog]");
  }

  function terminalConsole() {
    return $("[data-terminal-console]");
  }

  function terminalViewport() {
    return $("[data-terminal-viewport]");
  }

  function terminalCanvas() {
    return $("[data-terminal-canvas]");
  }

  function terminalKeySink() {
    return $("[data-terminal-key-sink]");
  }

  const ESC_CHAR = "\x1b";
  const CSI_INTRO = "\x1b\x5b";
  const OSC_INTRO = "\x1b\x5d";
  const KITTY_SUPPORTED_FLAGS = 1 | 8;
  const KITTY_KEY_STACK_MAX = 32;

  /* Quiet-dark KrewOS 16-color ANSI palette: neutral recessed black (#09090b),
   * muted chromatic accents matching the KrewOS obsidian UI, and WCAG AA (>= 4.5:1)
   * readability on --bg-canvas (#111114) for all foreground entries 1..=15. */
  const ANSI_PALETTE = [
    "#09090b", // 0 black (--bg-recessed)
    "#e27884", // 1 red (soft coral)
    "#62c99b", // 2 green (muted emerald)
    "#dfba6f", // 3 yellow (warm KrewOS amber)
    "#78a9e6", // 4 blue (calm celestial blue)
    "#bc8ee0", // 5 magenta (soft KrewOS amethyst)
    "#6ccad8", // 6 cyan (muted KrewOS cyan)
    "#dce2f2", // 7 white (default ink)
    "#7d8396", // 8 bright black / dim metadata (neutral slate, ~5.0:1 on #111114)
    "#ef949e", // 9 bright red
    "#85dcb4", // 10 bright green
    "#edd08e", // 11 bright yellow
    "#99c2f2", // 12 bright blue
    "#d2aef0", // 13 bright magenta
    "#8cdce8", // 14 bright cyan
    "#f5f7ff", // 15 bright white
  ];

  function color256ToCss(index) {
    if (index < 16) return ANSI_PALETTE[index] || "#dce2f2";
    if (index < 232) {
      const n = index - 16;
      const r = Math.floor(n / 36);
      const g = Math.floor((n % 36) / 6);
      const b = n % 6;
      const steps = [0, 95, 135, 175, 215, 255];
      return `rgb(${steps[r]}, ${steps[g]}, ${steps[b]})`;
    }
    const gray = 8 + (index - 232) * 10;
    return `rgb(${gray}, ${gray}, ${gray})`;
  }

  function defaultCell() {
    return {
      ch: " ",
      fg: null,
      bg: null,
      bold: false,
      dim: false,
      italic: false,
      underline: false,
      inverse: false,
    };
  }

  function makeRow(cols) {
    const row = new Array(cols);
    for (let i = 0; i < cols; i += 1) row[i] = defaultCell();
    return row;
  }

  function cloneStyle(style) {
    return {
      fg: style.fg,
      bg: style.bg,
      bold: style.bold,
      dim: style.dim,
      italic: style.italic,
      underline: style.underline,
      inverse: style.inverse,
    };
  }

  class VtScreen {
    constructor(cols, rows) {
      this.cols = Math.max(20, cols || 100);
      this.rows = Math.max(8, rows || 30);
      this.scrollback = [];
      this.maxScrollback = 1500;
      this.scrollbackTrimmed = 0;
      this.grid = [];
      this.altGrid = [];
      for (let r = 0; r < this.rows; r += 1) {
        this.grid.push(makeRow(this.cols));
        this.altGrid.push(makeRow(this.cols));
      }
      this.useAlt = false;
      this.cursorX = 0;
      this.cursorY = 0;
      this.savedX = 0;
      this.savedY = 0;
      this.altSavedX = 0;
      this.altSavedY = 0;
      this.scrollTop = 0;
      this.scrollBottom = this.rows - 1;
      this.cursorVisible = true;
      this.appCursorKeys = false;
      this.bracketedPaste = false;
      this.kittyKeyStack = [];
      this.altKittyKeyStack = [];
      this.modifyOtherKeys = 0;
      this._pendingReplies = null;
      this.style = {
        fg: null,
        bg: null,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        inverse: false,
      };
      this.parseState = "ground";
      this.csiBuf = "";
      this.oscBuf = "";
      this.utf8Decoder = typeof TextDecoder === "function" ? new TextDecoder("utf-8") : null;
      this.seq = 0;
      this.seeded = false;
      this.unseededChunks = [];
      this.scrollOffset = 0;
    }

    activeGrid() {
      return this.useAlt ? this.altGrid : this.grid;
    }

    activeKittyStack() {
      return this.useAlt ? this.altKittyKeyStack : this.kittyKeyStack;
    }

    kittyKeyFlags() {
      const stack = this.activeKittyStack();
      return stack.length > 0 ? stack[stack.length - 1] : 0;
    }

    emitReply(seq) {
      if (Array.isArray(this._pendingReplies) && seq) {
        this._pendingReplies.push(seq);
      }
    }

    resize(nextCols, nextRows) {
      const cols = Math.max(20, Math.min(320, nextCols));
      const rows = Math.max(8, Math.min(120, nextRows));
      if (cols === this.cols && rows === this.rows) return false;
      const resizeGrid = (oldGrid) => {
        const next = [];
        for (let r = 0; r < rows; r += 1) {
          const dst = makeRow(cols);
          if (r < oldGrid.length) {
            const src = oldGrid[r];
            const lim = Math.min(cols, src.length);
            for (let c = 0; c < lim; c += 1) dst[c] = src[c];
          }
          next.push(dst);
        }
        return next;
      };
      this.grid = resizeGrid(this.grid);
      this.altGrid = resizeGrid(this.altGrid);
      this.cols = cols;
      this.rows = rows;
      this.scrollTop = 0;
      this.scrollBottom = rows - 1;
      this.cursorX = Math.min(this.cursorX, cols - 1);
      this.cursorY = Math.min(this.cursorY, rows - 1);
      this.scrollOffset = Math.max(0, Math.min(this.maxScrollOffset(), this.scrollOffset));
      return true;
    }

    resetStyle() {
      this.style = {
        fg: null,
        bg: null,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        inverse: false,
      };
    }

    scrollUpRegion(top, bottom, count) {
      const grid = this.activeGrid();
      const span = Math.max(0, bottom - top + 1);
      if (span === 0) return;
      const maxUseful = !this.useAlt && top === 0 ? span + this.maxScrollback : span;
      const n = Math.min(maxUseful, Math.max(1, count || 1));
      for (let i = 0; i < n; i += 1) {
        const removed = grid.splice(top, 1)[0];
        if (!this.useAlt && top === 0 && removed) {
          this.scrollback.push(removed);
          if (this.scrollback.length > this.maxScrollback) {
            this.scrollback.shift();
            this.scrollbackTrimmed += 1;
          }
          if (this.scrollOffset > 0) {
            this.scrollOffset = Math.min(this.scrollback.length, this.scrollOffset + 1);
          }
        }
        grid.splice(bottom, 0, makeRow(this.cols));
      }
    }

    scrollDownRegion(top, bottom, count) {
      const grid = this.activeGrid();
      const span = Math.max(0, bottom - top + 1);
      if (span === 0) return;
      const n = Math.min(span, Math.max(1, count || 1));
      for (let i = 0; i < n; i += 1) {
        grid.splice(bottom, 1);
        grid.splice(top, 0, makeRow(this.cols));
      }
    }

    lineFeed() {
      if (this.cursorY === this.scrollBottom) {
        this.scrollUpRegion(this.scrollTop, this.scrollBottom, 1);
      } else if (this.cursorY < this.rows - 1) {
        this.cursorY += 1;
      }
    }

    putChar(ch) {
      if (this.cursorX >= this.cols) {
        this.cursorX = 0;
        this.lineFeed();
      }
      const grid = this.activeGrid();
      const row = grid[this.cursorY];
      if (row && row[this.cursorX]) {
        const st = cloneStyle(this.style);
        row[this.cursorX] = {
          ch,
          fg: st.fg,
          bg: st.bg,
          bold: st.bold,
          dim: st.dim,
          italic: st.italic,
          underline: st.underline,
          inverse: st.inverse,
        };
      }
      this.cursorX += 1;
    }

    applySgr(params) {
      const list = params.length ? params : [0];
      let i = 0;
      while (i < list.length) {
        const p = list[i];
        if (p === 0) {
          this.resetStyle();
        } else if (p === 1) {
          this.style.bold = true;
        } else if (p === 2) {
          this.style.dim = true;
        } else if (p === 3) {
          this.style.italic = true;
        } else if (p === 4) {
          this.style.underline = true;
        } else if (p === 7) {
          this.style.inverse = true;
        } else if (p === 22) {
          this.style.bold = false;
          this.style.dim = false;
        } else if (p === 23) {
          this.style.italic = false;
        } else if (p === 24) {
          this.style.underline = false;
        } else if (p === 27) {
          this.style.inverse = false;
        } else if (p >= 30 && p <= 37) {
          this.style.fg = ANSI_PALETTE[p - 30];
        } else if (p === 39) {
          this.style.fg = null;
        } else if (p >= 40 && p <= 47) {
          this.style.bg = ANSI_PALETTE[p - 40];
        } else if (p === 49) {
          this.style.bg = null;
        } else if (p >= 90 && p <= 97) {
          this.style.fg = ANSI_PALETTE[p - 90 + 8];
        } else if (p >= 100 && p <= 107) {
          this.style.bg = ANSI_PALETTE[p - 100 + 8];
        } else if (p === 38 || p === 48) {
          const isFg = p === 38;
          const mode = list[i + 1];
          if (mode === 5 && i + 2 < list.length) {
            const css = color256ToCss(Math.max(0, Math.min(255, list[i + 2])));
            if (isFg) this.style.fg = css;
            else this.style.bg = css;
            i += 2;
          } else if (mode === 2 && i + 4 < list.length) {
            const r = Math.max(0, Math.min(255, list[i + 2]));
            const g = Math.max(0, Math.min(255, list[i + 3]));
            const b = Math.max(0, Math.min(255, list[i + 4]));
            const css = `rgb(${r}, ${g}, ${b})`;
            if (isFg) this.style.fg = css;
            else this.style.bg = css;
            i += 4;
          }
        }
        i += 1;
      }
    }

    eraseInDisplay(mode) {
      const grid = this.activeGrid();
      if (mode === 2 || mode === 3) {
        for (let r = 0; r < this.rows; r += 1) {
          grid[r] = makeRow(this.cols);
        }
        if (mode === 3 && !this.useAlt) {
          this.scrollbackTrimmed += this.scrollback.length;
          this.scrollback = [];
          this.scrollOffset = 0;
        }
        return;
      }
      if (mode === 0) {
        this.eraseInLine(0);
        for (let r = this.cursorY + 1; r < this.rows; r += 1) {
          grid[r] = makeRow(this.cols);
        }
      } else if (mode === 1) {
        this.eraseInLine(1);
        for (let r = 0; r < this.cursorY; r += 1) {
          grid[r] = makeRow(this.cols);
        }
      }
    }

    eraseInLine(mode) {
      const grid = this.activeGrid();
      const row = grid[this.cursorY];
      if (!row) return;
      if (mode === 2) {
        for (let c = 0; c < this.cols; c += 1) row[c] = defaultCell();
      } else if (mode === 1) {
        const end = Math.min(this.cols - 1, this.cursorX);
        for (let c = 0; c <= end; c += 1) row[c] = defaultCell();
      } else {
        for (let c = Math.max(0, this.cursorX); c < this.cols; c += 1) row[c] = defaultCell();
      }
    }

    handleCsi(seqStr, finalChar) {
      const MAX_CSI_PARAM = 65535;
      const prefix =
        seqStr.length > 0 &&
        (seqStr[0] === "?" || seqStr[0] === ">" || seqStr[0] === "<" || seqStr[0] === "=")
          ? seqStr[0]
          : "";
      const body = prefix ? seqStr.slice(1) : seqStr;
      const params = body
        .split(";")
        .filter((s) => s.length > 0)
        .map((s) => Math.min(MAX_CSI_PARAM, Math.max(0, parseInt(s, 10) || 0)));
      const p0 = params[0] || 0;
      const p1 = params[1] || 0;

      if (prefix === "?") {
        if (finalChar === "u" && body === "") {
          this.emitReply(`${CSI_INTRO}?${this.kittyKeyFlags()}u`);
          return;
        }
        if (finalChar === "m" && params.length === 1 && p0 === 4) {
          this.emitReply(`${CSI_INTRO}>4;${this.modifyOtherKeys}m`);
          return;
        }
        const setMode = finalChar === "h";
        if (finalChar !== "h" && finalChar !== "l") return;
        for (const mode of params) {
          if (mode === 1) {
            this.appCursorKeys = setMode;
          } else if (mode === 25) {
            this.cursorVisible = setMode;
          } else if (mode === 2004) {
            this.bracketedPaste = setMode;
          } else if (mode === 47 || mode === 1047 || mode === 1049) {
            if (setMode && !this.useAlt) {
              this.altSavedX = this.cursorX;
              this.altSavedY = this.cursorY;
              this.useAlt = true;
              this.altKittyKeyStack = [];
              for (let r = 0; r < this.rows; r += 1) {
                this.altGrid[r] = makeRow(this.cols);
              }
              this.cursorX = 0;
              this.cursorY = 0;
              this.scrollOffset = 0;
            } else if (!setMode && this.useAlt) {
              this.useAlt = false;
              this.altKittyKeyStack = [];
              this.cursorX = Math.min(this.cols - 1, this.altSavedX);
              this.cursorY = Math.min(this.rows - 1, this.altSavedY);
              this.scrollOffset = Math.max(0, Math.min(this.maxScrollOffset(), this.scrollOffset));
            }
          }
        }
        return;
      }

      if (prefix === ">") {
        if (finalChar === "u") {
          const stack = this.activeKittyStack();
          if (stack.length >= KITTY_KEY_STACK_MAX) {
            stack.shift();
          }
          stack.push((params.length ? p0 : 0) & KITTY_SUPPORTED_FLAGS);
        } else if (finalChar === "m") {
          if (params.length === 0) {
            this.modifyOtherKeys = 0;
          } else if (p0 === 4) {
            this.modifyOtherKeys = Math.max(0, Math.min(2, params.length >= 2 ? p1 : 0));
          }
        }
        return;
      }

      if (prefix === "<") {
        if (finalChar === "u") {
          const stack = this.activeKittyStack();
          const count = Math.max(1, params.length ? p0 : 1);
          for (let i = 0; i < count && stack.length > 0; i += 1) {
            stack.pop();
          }
        }
        return;
      }

      if (prefix === "=") {
        if (finalChar === "u") {
          const stack = this.activeKittyStack();
          const flags = (params.length ? p0 : 0) & KITTY_SUPPORTED_FLAGS;
          const mode = params.length >= 2 ? p1 : 1;
          const cur = stack.length > 0 ? stack[stack.length - 1] : 0;
          let next = cur;
          if (mode === 1) {
            next = flags;
          } else if (mode === 2) {
            next = cur | flags;
          } else if (mode === 3) {
            next = cur & ~flags;
          }
          if (stack.length > 0) {
            stack[stack.length - 1] = next;
          } else {
            stack.push(next);
          }
        }
        return;
      }

      const grid = this.activeGrid();
      switch (finalChar) {
        case "A":
          this.cursorY = Math.max(this.scrollTop, this.cursorY - Math.max(1, p0));
          break;
        case "B":
          this.cursorY = Math.min(this.scrollBottom, this.cursorY + Math.max(1, p0));
          break;
        case "C":
          this.cursorX = Math.min(this.cols - 1, this.cursorX + Math.max(1, p0));
          break;
        case "D":
          this.cursorX = Math.max(0, this.cursorX - Math.max(1, p0));
          break;
        case "E":
          this.cursorY = Math.min(this.rows - 1, this.cursorY + Math.max(1, p0));
          this.cursorX = 0;
          break;
        case "F":
          this.cursorY = Math.max(0, this.cursorY - Math.max(1, p0));
          this.cursorX = 0;
          break;
        case "G":
          this.cursorX = Math.max(0, Math.min(this.cols - 1, Math.max(1, p0) - 1));
          break;
        case "d":
          this.cursorY = Math.max(0, Math.min(this.rows - 1, Math.max(1, p0) - 1));
          break;
        case "H":
        case "f": {
          const row = Math.max(1, p0) - 1;
          const col = Math.max(1, p1) - 1;
          this.cursorY = Math.max(0, Math.min(this.rows - 1, row));
          this.cursorX = Math.max(0, Math.min(this.cols - 1, col));
          break;
        }
        case "J":
          this.eraseInDisplay(p0);
          break;
        case "K":
          this.eraseInLine(p0);
          break;
        case "X": {
          const row = grid[this.cursorY];
          if (row) {
            const n = Math.max(1, p0);
            for (let c = this.cursorX; c < Math.min(this.cols, this.cursorX + n); c += 1) {
              row[c] = defaultCell();
            }
          }
          break;
        }
        case "L":
          if (this.cursorY >= this.scrollTop && this.cursorY <= this.scrollBottom) {
            this.scrollDownRegion(this.cursorY, this.scrollBottom, Math.max(1, p0));
          }
          break;
        case "M":
          if (this.cursorY >= this.scrollTop && this.cursorY <= this.scrollBottom) {
            this.scrollUpRegion(this.cursorY, this.scrollBottom, Math.max(1, p0));
          }
          break;
        case "P": {
          const row = grid[this.cursorY];
          if (row) {
            const n = Math.min(Math.max(0, this.cols - this.cursorX), Math.max(1, p0));
            row.splice(this.cursorX, n);
            while (row.length < this.cols) row.push(defaultCell());
          }
          break;
        }
        case "@": {
          const row = grid[this.cursorY];
          if (row) {
            const n = Math.min(Math.max(0, this.cols - this.cursorX), Math.max(1, p0));
            for (let i = 0; i < n; i += 1) {
              row.splice(this.cursorX, 0, defaultCell());
              row.pop();
            }
          }
          break;
        }
        case "S":
          this.scrollUpRegion(this.scrollTop, this.scrollBottom, Math.max(1, p0));
          break;
        case "T":
          this.scrollDownRegion(this.scrollTop, this.scrollBottom, Math.max(1, p0));
          break;
        case "r": {
          const top = Math.max(1, p0) - 1;
          const bot = (p1 ? p1 : this.rows) - 1;
          if (top < bot && bot < this.rows) {
            this.scrollTop = top;
            this.scrollBottom = bot;
            this.cursorX = 0;
            this.cursorY = 0;
          }
          break;
        }
        case "s":
          this.savedX = this.cursorX;
          this.savedY = this.cursorY;
          break;
        case "u":
          this.cursorX = Math.min(this.cols - 1, this.savedX);
          this.cursorY = Math.min(this.rows - 1, this.savedY);
          break;
        case "m":
          this.applySgr(params);
          break;
        case "c":
          if (params.length === 0 || (params.length === 1 && p0 === 0)) {
            this.emitReply(`${CSI_INTRO}?62;22c`);
          }
          break;
        default:
          break;
      }
    }

    feedText(text, opts) {
      if (!text) return;
      const collectReplies = Boolean(opts && typeof opts.onReply === "function");
      const prevReplies = this._pendingReplies;
      const replies = collectReplies ? [] : null;
      if (collectReplies) {
        this._pendingReplies = replies;
      }
      try {
        for (let i = 0; i < text.length; i += 1) {
          const ch = text[i];
          const code = ch.charCodeAt(0);
          if (this.parseState === "ground") {
            if (code === 0x1b) {
              this.parseState = "esc";
            } else if (code === 0x0d) {
              this.cursorX = 0;
            } else if (code === 0x0a || code === 0x0b || code === 0x0c) {
              this.lineFeed();
            } else if (code === 0x08) {
              this.cursorX = Math.max(0, this.cursorX - 1);
            } else if (code === 0x09) {
              const nextTab = (Math.floor(this.cursorX / 8) + 1) * 8;
              this.cursorX = Math.min(this.cols - 1, nextTab);
            } else if (code >= 0x20) {
              this.putChar(ch);
            }
          } else if (this.parseState === "esc") {
            if (code === 0x5b) {
              this.parseState = "csi";
              this.csiBuf = "";
            } else if (code === 0x5d) {
              this.parseState = "osc";
              this.oscBuf = "";
            } else if (ch === "(" || ch === ")") {
              this.parseState = "charset";
            } else if (ch === "7") {
              this.savedX = this.cursorX;
              this.savedY = this.cursorY;
              this.parseState = "ground";
            } else if (ch === "8") {
              this.cursorX = Math.min(this.cols - 1, this.savedX);
              this.cursorY = Math.min(this.rows - 1, this.savedY);
              this.parseState = "ground";
            } else if (ch === "M") {
              if (this.cursorY === this.scrollTop) {
                this.scrollDownRegion(this.scrollTop, this.scrollBottom, 1);
              } else if (this.cursorY > 0) {
                this.cursorY -= 1;
              }
              this.parseState = "ground";
            } else if (ch === "D") {
              this.lineFeed();
              this.parseState = "ground";
            } else if (ch === "E") {
              this.cursorX = 0;
              this.lineFeed();
              this.parseState = "ground";
            } else if (ch === "c") {
              this.resetStyle();
              this.eraseInDisplay(2);
              this.cursorX = 0;
              this.cursorY = 0;
              this.kittyKeyStack = [];
              this.altKittyKeyStack = [];
              this.modifyOtherKeys = 0;
              this.parseState = "ground";
            } else {
              this.parseState = "ground";
            }
          } else if (this.parseState === "charset") {
            this.parseState = "ground";
          } else if (this.parseState === "csi") {
            if (code >= 0x40 && code <= 0x7e) {
              this.handleCsi(this.csiBuf, ch);
              this.parseState = "ground";
            } else {
              this.csiBuf += ch;
              if (this.csiBuf.length > 64) this.parseState = "ground";
            }
          } else if (this.parseState === "osc") {
            if (code === 0x07) {
              this.parseState = "ground";
            } else if (code === 0x1b) {
              this.parseState = "osc_esc";
            } else if (this.oscBuf.length < 256) {
              this.oscBuf += ch;
            }
          } else if (this.parseState === "osc_esc") {
            this.parseState = "ground";
          }
        }
        this.scrollOffset = Math.max(0, Math.min(this.maxScrollOffset(), this.scrollOffset));
      } finally {
        if (collectReplies) {
          this._pendingReplies = prevReplies;
          if (replies.length > 0) {
            opts.onReply(replies.join(""));
          }
        }
      }
    }

    feedBase64(b64, opts) {
      if (!b64 || typeof atob !== "function") return;
      try {
        const bin = atob(b64);
        const bytes = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i += 1) {
          bytes[i] = bin.charCodeAt(i);
        }
        const text = this.utf8Decoder
          ? this.utf8Decoder.decode(bytes, { stream: true })
          : bin;
        this.feedText(text, opts);
      } catch (_) {
        // Ignore malformed base64 chunk.
      }
    }

    allLines() {
      const grid = this.activeGrid();
      if (this.useAlt) return grid;
      return this.scrollback.concat(grid);
    }

    maxScrollOffset() {
      return Math.max(0, this.allLines().length - this.rows);
    }

    lineBase() {
      return this.useAlt ? 0 : this.scrollbackTrimmed;
    }

    visibleStartIndex() {
      const lines = this.allLines();
      const total = lines.length;
      const maxOffset = Math.max(0, total - this.rows);
      const offset = Math.max(0, Math.min(maxOffset, this.scrollOffset));
      return Math.max(0, total - this.rows - offset);
    }

    bufferLineForVisibleRow(visRow) {
      const clamped = Math.max(0, Math.min(this.rows - 1, visRow));
      return this.lineBase() + this.visibleStartIndex() + clamped;
    }

    scrollBy(deltaLines) {
      if (this.useAlt || !deltaLines) return 0;
      const maxOffset = this.maxScrollOffset();
      const prev = Math.max(0, Math.min(maxOffset, this.scrollOffset));
      const next = Math.max(0, Math.min(maxOffset, prev + deltaLines));
      this.scrollOffset = next;
      return next - prev;
    }

    visibleRows() {
      const lines = this.allLines();
      const start = this.visibleStartIndex();
      return lines.slice(start, start + this.rows);
    }

    tailText(lineLimit) {
      const lines = this.allLines();
      const out = [];
      for (let i = 0; i < lines.length; i += 1) {
        const row = lines[i];
        let s = "";
        for (let c = 0; c < row.length; c += 1) s += row[c].ch;
        out.push(s.replace(/\s+$/, ""));
      }
      while (out.length > 0 && !out[out.length - 1]) out.pop();
      const slice = out.slice(Math.max(0, out.length - (lineLimit || 25)));
      return slice.join("\n");
    }
  }

  const terminalScreens = new Map();
  const EXEC_OUTPUT_PIN_SLACK_PX = 24;
  const terminalExecScrollState = new Map();
  const observedExecOutputs = new WeakSet();
  const TERMINAL_DRAG_SCROLL_TICK_MS = 16;
  const TERMINAL_DRAG_SCROLL_BASE_LPS = 8;
  const TERMINAL_DRAG_SCROLL_GAIN_LPS_PER_PX = 1.0;
  const TERMINAL_DRAG_SCROLL_MAX_LPS = 75;
  let terminalRenderFrame = 0;
  let terminalRefreshSeq = 0;
  let terminalSelection = null;
  let terminalDragging = false;
  let terminalDragOrigin = null;
  let terminalDragStartPx = null;
  let terminalDragLastPx = null;
  let terminalDragScrollTimer = 0;
  let terminalDragScrollDir = 0;
  let terminalDragScrollLastTs = 0;
  let terminalDragScrollCarry = 0;
  let terminalObservedViewport = null;
  let terminalResizeObserver = null;

  function resetTerminalExecScrollState() {
    terminalExecScrollState.clear();
  }

  function execOutputDistanceFromBottom(pre) {
    return Math.max(0, (pre.scrollHeight || 0) - (pre.scrollTop || 0) - (pre.clientHeight || 0));
  }

  function isExecOutputAtBottom(pre) {
    return execOutputDistanceFromBottom(pre) <= EXEC_OUTPUT_PIN_SLACK_PX;
  }

  function onExecOutputScrolled(event) {
    const pre = event && (event.currentTarget || event.target);
    if (!pre || typeof pre.getAttribute !== "function") return;
    const execId = pre.getAttribute("data-terminal-exec-output") || "";
    if (!execId || execId === "exec-template") return;
    const prev = terminalExecScrollState.get(execId) || { pinned: true, top: 0 };
    const top = pre.scrollTop || 0;
    let pinned = prev.pinned;
    if (isExecOutputAtBottom(pre)) {
      pinned = true;
    } else if (top < prev.top) {
      pinned = false;
    }
    terminalExecScrollState.set(execId, { pinned, top });
  }

  function syncTerminalExecOutputs(rootEl) {
    const scope = rootEl || terminalConsole();
    if (!scope) return;
    const pres = $$("[data-terminal-exec-output]", scope);
    for (const pre of pres) {
      const execId = pre.getAttribute("data-terminal-exec-output") || "";
      if (!execId || execId === "exec-template") continue;
      if (!observedExecOutputs.has(pre) && typeof pre.addEventListener === "function") {
        observedExecOutputs.add(pre);
        pre.addEventListener("scroll", onExecOutputScrolled, { passive: true });
      }
      const state = terminalExecScrollState.get(execId);
      if (!state || state.pinned) {
        pre.scrollTop = pre.scrollHeight || 0;
        terminalExecScrollState.set(execId, { pinned: true, top: pre.scrollTop || 0 });
      } else {
        pre.scrollTop = state.top;
        terminalExecScrollState.set(execId, { pinned: false, top: pre.scrollTop || 0 });
      }
    }
  }

  function decodeUtf8Base64(b64) {
    if (!b64 || typeof atob !== "function") return "";
    try {
      const bin = atob(b64);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i += 1) {
        bytes[i] = bin.charCodeAt(i);
      }
      if (typeof TextDecoder === "function") {
        return new TextDecoder("utf-8").decode(bytes);
      }
      return bin;
    } catch (_) {
      return "";
    }
  }

  function escapeSelectorAttr(value) {
    if (typeof cssEscape === "function") return cssEscape(value);
    return String(value ?? "").replace(/["\\]/g, "\\$&");
  }

  function appendExecOutputChunk(rootEl, execId, chunkB64) {
    const scope = rootEl || terminalConsole();
    if (!scope || !execId || !chunkB64) return false;
    const pre = $(`[data-terminal-exec-output="${escapeSelectorAttr(execId)}"]`, scope);
    if (!pre) return false;
    const chunkText = decodeUtf8Base64(chunkB64);
    if (!chunkText) return false;
    const codeEl = $("code", pre) || pre;
    const currentText = codeEl.textContent || "";
    if (currentText === "Waiting for output…") {
      if (typeof codeEl.replaceChildren === "function") {
        codeEl.replaceChildren(chunkText);
      }
    } else if (typeof codeEl.append === "function") {
      codeEl.append(chunkText);
    }
    const copyBtn = $(
      `[data-terminal-exec-id="${escapeSelectorAttr(execId)}"] [data-terminal-exec-copy]`,
      scope,
    );
    if (copyBtn && typeof copyBtn.setAttribute === "function") {
      copyBtn.setAttribute("data-terminal-exec-raw", codeEl.textContent || "");
    }
    syncTerminalExecOutputs(scope);
    return true;
  }

  function encodeUtf8Base64(str) {
    if (!str) return "";
    try {
      if (typeof TextEncoder === "function") {
        const bytes = new TextEncoder().encode(str);
        let bin = "";
        for (let i = 0; i < bytes.length; i += 1) {
          bin += String.fromCharCode(bytes[i]);
        }
        return btoa(bin);
      }
      return btoa(unescape(encodeURIComponent(str)));
    } catch (_) {
      return "";
    }
  }

  function screenKey(agentId, tabId) {
    return `${agentId}::${tabId}`;
  }

  function currentTerminalTarget() {
    const consoleEl = terminalConsole();
    if (!consoleEl) return null;
    const agentId = consoleEl.getAttribute("data-terminal-agent") || "";
    const tabId = consoleEl.getAttribute("data-terminal-active-tab") || "main";
    if (!agentId) return null;
    return { consoleEl, agentId, tabId };
  }

  function seedScreenFromBuffer(agentId, tabId, seq, b64) {
    const key = screenKey(agentId, tabId);
    clearTerminalEmptyResync(key);
    const prev = terminalScreens.get(key);
    const cols = prev ? prev.cols : 100;
    const rows = prev ? prev.rows : 30;
    const snapshotSeq = seq || 0;
    const screen = new VtScreen(cols, rows);
    if (b64) {
      screen.feedBase64(b64);
    }
    let finalSeq = snapshotSeq;
    if (prev && !prev.seeded && prev.unseededChunks.length > 0) {
      for (const item of prev.unseededChunks) {
        if (item.seq > snapshotSeq && item.b64) {
          screen.feedBase64(item.b64);
          if (item.seq > finalSeq) finalSeq = item.seq;
        }
      }
    }
    screen.seq = finalSeq;
    screen.seeded = true;
    terminalScreens.set(key, screen);
    return screen;
  }

  function applyTerminalTabSnapshot(agentId, tabId, tab) {
    if (!agentId || !tabId || !tab || typeof tab.seq !== "number" || !tab.buffer_b64) {
      return false;
    }
    const latestScreen = getOrSeedScreen(agentId, tabId);
    if (tab.seq > latestScreen.seq || !latestScreen.seeded) {
      seedScreenFromBuffer(agentId, tabId, tab.seq, tab.buffer_b64);
      const curr = currentTerminalTarget();
      if (curr && curr.agentId === agentId && curr.tabId === tabId) {
        scheduleTerminalRender();
      }
      return true;
    }
    return false;
  }

  function getOrSeedScreen(agentId, tabId) {
    const key = screenKey(agentId, tabId);
    let screen = terminalScreens.get(key);
    if (!screen) {
      screen = new VtScreen(100, 30);
      terminalScreens.set(key, screen);
    }
    const consoleEl = terminalConsole();
    const isPending =
      consoleEl &&
      typeof consoleEl.hasAttribute === "function" &&
      consoleEl.hasAttribute("data-pending");
    if (consoleEl && !isPending && consoleEl.getAttribute("data-terminal-agent") === agentId) {
      const tabGroup = $(
        `[data-terminal-tab-group][data-terminal-tab-id="${escapeSelectorAttr(tabId)}"]`,
        consoleEl,
      );
      if (tabGroup) {
        const tabAgent = tabGroup.getAttribute("data-terminal-tab-agent") || "";
        if (!tabAgent || tabAgent === agentId) {
          const seq = parseInt(tabGroup.getAttribute("data-terminal-tab-seq") || "0", 10) || 0;
          const b64 = tabGroup.getAttribute("data-terminal-tab-buffer") || "";
          if (b64 && (seq > screen.seq || !screen.seeded)) {
            screen = seedScreenFromBuffer(agentId, tabId, seq, b64);
          }
        }
      }
    }
    return screen;
  }

  function cellMetrics(ctx) {
    ctx.font = '14px "Iosevka Term", ui-monospace, "SFMono-Regular", Menlo, Monaco, Consolas, monospace';
    const measured = ctx.measureText("M");
    const cellW = Math.max(6, measured.width || 7);
    const cellH = 19;
    return { cellW, cellH, padX: 12, padY: 10 };
  }

  function rowLastContentCol(row) {
    if (!row) return -1;
    for (let c = row.length - 1; c >= 0; c -= 1) {
      const cell = row[c];
      if (cell && ((cell.ch && cell.ch !== " ") || cell.bg || cell.inverse)) {
        return c;
      }
    }
    return -1;
  }

  function selectionMatchesScreen(selection, target, screen) {
    if (!selection || !target || !screen) return false;
    return (
      selection.agentId === target.agentId &&
      selection.tabId === target.tabId &&
      selection.useAlt === Boolean(screen.useAlt)
    );
  }

  function normalizedTerminalSelection() {
    if (!terminalSelection) return null;
    const a = terminalSelection.start;
    const b = terminalSelection.end;
    if (!a || !b) return null;
    if (a.line === b.line && a.col === b.col && !terminalSelection.singleCell) return null;
    const first = a.line < b.line || (a.line === b.line && a.col <= b.col) ? a : b;
    const last = first === a ? b : a;
    return { first, last };
  }

  function cellSelectionContains(absLine, colIdx, row, precomputedLastCol) {
    const range = normalizedTerminalSelection();
    if (!range) return false;
    const lastContentCol =
      typeof precomputedLastCol === "number" ? precomputedLastCol : rowLastContentCol(row);
    if (lastContentCol < 0 || colIdx > lastContentCol) return false;
    const { first, last } = range;
    if (absLine < first.line || absLine > last.line) return false;
    if (first.line === last.line) return colIdx >= first.col && colIdx <= last.col;
    if (absLine === first.line) return colIdx >= first.col;
    if (absLine === last.line) return colIdx <= last.col;
    return true;
  }

  function selectedTerminalText(screen) {
    if (!terminalSelection || !screen) return "";
    const target = currentTerminalTarget();
    if (target && !selectionMatchesScreen(terminalSelection, target, screen)) return "";
    if (terminalSelection.useAlt !== Boolean(screen.useAlt)) return "";
    const range = normalizedTerminalSelection();
    if (!range) return "";
    const { first, last } = range;
    const all = screen.allLines();
    const base = screen.lineBase();
    const startIdx = Math.max(0, first.line - base);
    const endIdx = Math.min(all.length - 1, last.line - base);
    if (startIdx > endIdx) return "";
    const lines = [];
    for (let idx = startIdx; idx <= endIdx; idx += 1) {
      const row = all[idx];
      if (!row) continue;
      const absLine = base + idx;
      const lastCol = rowLastContentCol(row);
      if (lastCol < 0) {
        if (first.line !== last.line) lines.push("");
        continue;
      }
      const cStart = absLine === first.line ? Math.max(0, first.col) : 0;
      const cEnd = absLine === last.line ? Math.min(lastCol, last.col) : lastCol;
      if (cStart > cEnd) continue;
      let s = "";
      for (let c = cStart; c <= cEnd; c += 1) s += row[c].ch;
      lines.push(s.replace(/\s+$/, ""));
    }
    return lines.join("\n").trim();
  }

  function isWhiteAnsiColor(color) {
    return color === ANSI_PALETTE[7] || color === ANSI_PALETTE[15];
  }

  function isDarkAnsiColor(color) {
    return (
      !color ||
      color === ANSI_PALETTE[0] ||
      color === "#000000" ||
      color === "#09090b" ||
      color === "#040509" ||
      color === "#111114"
    );
  }

  function resolveTerminalCellColors(cell) {
    const defaultFg = "#dce2f2";
    const defaultBg = "#111114";
    const darkHighlightBg = "#26262b";
    const darkHighlightFg = "#f5f7ff";
    let fg = cell.fg || defaultFg;
    let bg = cell.bg || null;
    if (cell.inverse) {
      const rawFg = cell.fg;
      const rawBg = cell.bg;
      if ((!rawFg || isWhiteAnsiColor(rawFg)) && isDarkAnsiColor(rawBg)) {
        return { fg: darkHighlightFg, bg: darkHighlightBg };
      }
      fg = rawBg || defaultBg;
      bg = rawFg || defaultFg;
    } else if (isWhiteAnsiColor(cell.bg) && isDarkAnsiColor(cell.fg)) {
      return { fg: darkHighlightFg, bg: darkHighlightBg };
    }
    return { fg, bg };
  }

  function drawTerminalCanvas() {
    terminalRenderFrame = 0;
    const target = currentTerminalTarget();
    const canvas = terminalCanvas();
    const viewport = terminalViewport();
    if (!target || !canvas || !viewport) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const rect = viewport.getBoundingClientRect();
    const width = Math.max(240, Math.floor(rect.width || 720));
    const height = Math.max(180, Math.floor(rect.height || 420));
    const dpr = Math.max(1, window.devicePixelRatio || 1);
    if (canvas.width !== Math.floor(width * dpr) || canvas.height !== Math.floor(height * dpr)) {
      canvas.width = Math.floor(width * dpr);
      canvas.height = Math.floor(height * dpr);
    }

    ctx.save();
    ctx.scale(dpr, dpr);
    const metrics = cellMetrics(ctx);
    const screen = getOrSeedScreen(target.agentId, target.tabId);
    const hue = parseInt(target.consoleEl.getAttribute("data-terminal-hue") || "200", 10) || 200;

    ctx.clearRect(0, 0, width, height);

    const rows = screen.visibleRows();
    const visStart = screen.visibleStartIndex();
    const lineBase = screen.lineBase();
    const selectionActive = selectionMatchesScreen(terminalSelection, target, screen);

    ctx.textBaseline = "top";
    for (let r = 0; r < rows.length; r += 1) {
      const row = rows[r];
      const absLine = lineBase + visStart + r;
      const lastContentCol = selectionActive ? rowLastContentCol(row) : -1;
      const y = metrics.padY + r * metrics.cellH;

      for (let c = 0; c < row.length; c += 1) {
        const cell = row[c];
        const x = metrics.padX + c * metrics.cellW;
        const cellX0 = Math.round(x);
        const cellX1 = Math.round(metrics.padX + (c + 1) * metrics.cellW);
        const cellWInt = Math.max(1, cellX1 - cellX0);
        const { fg, bg } = resolveTerminalCellColors(cell);
        if (bg) {
          ctx.fillStyle = bg;
          ctx.fillRect(cellX0, y, cellWInt, metrics.cellH);
        }
        if (selectionActive && cellSelectionContains(absLine, c, row, lastContentCol)) {
          ctx.fillStyle = `hsla(${hue}, 82%, 62%, 0.28)`;
          ctx.fillRect(cellX0, y, cellWInt, metrics.cellH);
        }
        if (cell.ch && cell.ch !== " ") {
          const weight = cell.bold ? "600 " : "";
          const slant = cell.italic ? "italic " : "";
          ctx.font = `${slant}${weight}14px "Iosevka Term", ui-monospace, "SFMono-Regular", Menlo, Monaco, Consolas, monospace`;
          ctx.fillStyle = fg;
          ctx.globalAlpha = cell.dim ? 0.62 : 1;
          ctx.fillText(cell.ch, x, y + 2);
          ctx.globalAlpha = 1;
        }
        if (cell.underline) {
          ctx.fillStyle = fg;
          ctx.fillRect(cellX0, y + metrics.cellH - 2, cellWInt, 1);
        }
      }
    }

    if (screen.cursorVisible && screen.scrollOffset === 0) {
      const cCol = Math.min(screen.cols - 1, screen.cursorX);
      const cx = metrics.padX + cCol * metrics.cellW;
      const cx0 = Math.round(cx);
      const cx1 = Math.round(metrics.padX + (cCol + 1) * metrics.cellW);
      const cw = Math.max(1, cx1 - cx0);
      const cy = metrics.padY + Math.min(screen.rows - 1, screen.cursorY) * metrics.cellH;
      const sink = terminalKeySink();
      const dialog = terminalDialog();
      const focused =
        document.activeElement === sink ||
        document.activeElement === viewport ||
        (Boolean(dialog && dialog.open) && !isAuxiliaryTerminalInput(document.activeElement));
      ctx.fillStyle = `hsl(${hue}, 85%, 68%)`;
      if (focused) {
        ctx.globalAlpha = 0.78;
        ctx.fillRect(cx0, cy + 1, cw, metrics.cellH - 2);
        ctx.globalAlpha = 1;
        const under =
          rows[screen.cursorY] && rows[screen.cursorY][screen.cursorX]
            ? rows[screen.cursorY][screen.cursorX].ch
            : " ";
        if (under && under !== " ") {
          ctx.font = '600 14px "Iosevka Term", ui-monospace, "SFMono-Regular", Menlo, Monaco, Consolas, monospace';
          ctx.fillStyle = "#040509";
          ctx.fillText(under, cx, cy + 2);
        }
      } else {
        ctx.strokeStyle = `hsl(${hue}, 85%, 68%)`;
        ctx.lineWidth = 1.2;
        ctx.strokeRect(cx0 + 0.5, cy + 1.5, Math.max(1, cw - 1), metrics.cellH - 3);
      }
    }

    ctx.restore();
  }

  function scheduleTerminalRender() {
    if (terminalRenderFrame) return;
    terminalRenderFrame = requestAnimationFrame(drawTerminalCanvas);
  }

  let terminalResizePatchTimer = 0;
  let terminalEmptyResyncTimer = 0;
  let terminalEmptyResyncKey = "";
  const TERMINAL_EMPTY_RESYNC_DELAYS_MS = [300, 900, 2000];

  function clearTerminalEmptyResync(onlyKey = "") {
    if (onlyKey && terminalEmptyResyncKey !== onlyKey) return;
    if (terminalEmptyResyncTimer && typeof clearTimeout === "function") {
      clearTimeout(terminalEmptyResyncTimer);
    }
    terminalEmptyResyncTimer = 0;
    terminalEmptyResyncKey = "";
  }

  function scheduleEmptyScreenResync(agentId, tabId, apiPath, attempt = 0) {
    if (!agentId || !tabId || !apiPath) return;
    if (typeof setTimeout !== "function" || typeof getJson !== "function") return;
    if (attempt >= TERMINAL_EMPTY_RESYNC_DELAYS_MS.length) return;
    const key = screenKey(agentId, tabId);
    const screen = terminalScreens.get(key);
    if (screen && (screen.seeded || screen.seq > 0)) return;
    clearTerminalEmptyResync();
    terminalEmptyResyncKey = key;
    const delay = TERMINAL_EMPTY_RESYNC_DELAYS_MS[attempt];
    terminalEmptyResyncTimer = setTimeout(async () => {
      if (terminalEmptyResyncKey !== key) return;
      terminalEmptyResyncTimer = 0;
      const dialog = terminalDialog();
      const curr = currentTerminalTarget();
      if (!dialog || !dialog.open || !curr || curr.agentId !== agentId || curr.tabId !== tabId) {
        terminalEmptyResyncKey = "";
        return;
      }
      const live = terminalScreens.get(key);
      if (live && (live.seeded || live.seq > 0)) {
        terminalEmptyResyncKey = "";
        return;
      }
      const reply = await getJson(apiPath);
      if (terminalEmptyResyncKey !== key) return;
      const tabs =
        reply && reply.ok && reply.json && Array.isArray(reply.json.tabs) ? reply.json.tabs : [];
      const matched = tabs.find((t) => t && t.id === tabId) || null;
      if (matched && applyTerminalTabSnapshot(agentId, tabId, matched)) {
        return;
      }
      terminalEmptyResyncKey = "";
      scheduleEmptyScreenResync(agentId, tabId, apiPath, attempt + 1);
    }, delay);
  }

  async function syncTerminalDimensions(immediatePatch = false) {
    const target = currentTerminalTarget();
    const canvas = terminalCanvas();
    const viewport = terminalViewport();
    if (!target || !canvas || !viewport) return;
    const dialog = terminalDialog();
    if (!dialog || !dialog.open) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const rect = viewport.getBoundingClientRect();
    if (rect.width < 100 || rect.height < 80) return;
    const metrics = cellMetrics(ctx);
    const cols = Math.max(
      40,
      Math.min(260, Math.floor((rect.width - metrics.padX * 2) / metrics.cellW)),
    );
    const rows = Math.max(
      10,
      Math.min(100, Math.floor((rect.height - metrics.padY * 2) / metrics.cellH)),
    );
    const screen = getOrSeedScreen(target.agentId, target.tabId);
    const changed = screen.resize(cols, rows);
    scheduleTerminalRender();
    if (changed) {
      const itemPath = target.consoleEl.getAttribute("data-terminal-active-item-path") || "";
      const patchAgent = target.agentId;
      const patchTab = target.tabId;
      if (itemPath) {
        if (terminalResizePatchTimer && typeof clearTimeout === "function") {
          clearTimeout(terminalResizePatchTimer);
          terminalResizePatchTimer = 0;
        }
        const applyPatchReply = (reply) => {
          if (reply && reply.ok && reply.json) {
            applyTerminalTabSnapshot(patchAgent, patchTab, reply.json);
          }
        };
        if (immediatePatch || typeof setTimeout !== "function") {
          applyPatchReply(await sendJson("PATCH", itemPath, { cols, rows }));
        } else {
          terminalResizePatchTimer = setTimeout(() => {
            terminalResizePatchTimer = 0;
            void sendJson("PATCH", itemPath, { cols, rows }).then(applyPatchReply);
          }, 80);
        }
      }
    }
  }

  // Keep each HTTP input chunk at <= 32 KiB UTF-8 so multi-hundred-KiB pastes
  // (e.g. multi-cluster kubeconfigs) stream transparently under the server's
  // 64 KiB `MAX_TERMINAL_INPUT_BYTES` per-request DoS guard.
  const PTY_INPUT_CHUNK_MAX_BYTES = 32 * 1024;
  const ptyInputQueue = [];
  let ptyInputFlushing = false;

  function utf8ChunkEndIndex(str, maxBytes) {
    if (!str || maxBytes <= 0) return 0;
    if (str.length * 3 <= maxBytes) return str.length;
    let bytes = 0;
    let i = 0;
    while (i < str.length) {
      const code = str.charCodeAt(i);
      let stepUnits = 1;
      let stepBytes = 1;
      if (code <= 0x7f) {
        stepBytes = 1;
      } else if (code <= 0x7ff) {
        stepBytes = 2;
      } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < str.length) {
        const next = str.charCodeAt(i + 1);
        if (next >= 0xdc00 && next <= 0xdfff) {
          stepUnits = 2;
          stepBytes = 4;
        } else {
          stepBytes = 3;
        }
      } else {
        stepBytes = 3;
      }
      if (bytes + stepBytes > maxBytes && i > 0) {
        break;
      }
      bytes += stepBytes;
      i += stepUnits;
    }
    return i;
  }

  function isAltGraphEvent(event) {
    if (!event) return false;
    if (event.ctrlKey && event.altKey) return true;
    if (typeof event.getModifierState === "function" && event.getModifierState("AltGraph")) {
      return true;
    }
    return false;
  }

  async function flushPtyInputQueue() {
    if (ptyInputFlushing) return;
    ptyInputFlushing = true;
    try {
      while (ptyInputQueue.length > 0) {
        const head = ptyInputQueue[0];
        if (!head || !head.text || !head.inputPath) {
          ptyInputQueue.shift();
          continue;
        }
        const endIdx = utf8ChunkEndIndex(head.text, PTY_INPUT_CHUNK_MAX_BYTES);
        if (endIdx <= 0) {
          ptyInputQueue.shift();
          continue;
        }
        const chunk = head.text.slice(0, endIdx);
        if (endIdx >= head.text.length) {
          ptyInputQueue.shift();
        } else {
          head.text = head.text.slice(endIdx);
        }
        const screen = getOrSeedScreen(head.agentId, head.tabId);
        if (!head.preserveScroll && screen.scrollOffset !== 0) {
          screen.scrollOffset = 0;
          scheduleTerminalRender();
        }
        const dataB64 = encodeUtf8Base64(chunk);
        if (!dataB64) continue;
        const reply = await postJson(head.inputPath, { data_b64: dataB64 });
        if (!reply || !reply.ok) {
          while (ptyInputQueue.length > 0 && ptyInputQueue[0].inputPath === head.inputPath) {
            ptyInputQueue.shift();
          }
          continue;
        }
        if (reply.json) {
          if (
            reply.json.exited ||
            reply.json.tab === null ||
            (reply.json.tab && reply.json.tab.running === false)
          ) {
            while (
              ptyInputQueue.length > 0 &&
              ptyInputQueue[0].agentId === head.agentId &&
              ptyInputQueue[0].tabId === head.tabId
            ) {
              ptyInputQueue.shift();
            }
            handleTerminalTabExited(head.agentId, head.tabId);
            continue;
          }
          if (reply.json.tab) {
            applyTerminalTabSnapshot(head.agentId, head.tabId, reply.json.tab);
          }
        }
      }
    } finally {
      ptyInputFlushing = false;
    }
  }

  async function enqueuePtyWrite(agentId, tabId, inputPath, rawText, preserveScroll) {
    if (!agentId || !tabId || !inputPath || !rawText) return;
    const normalized = String(rawText).replace(/\r\n/g, "\n");
    if (!normalized) return;
    const tail = ptyInputQueue[ptyInputQueue.length - 1];
    if (
      tail &&
      tail.agentId === agentId &&
      tail.tabId === tabId &&
      tail.inputPath === inputPath
    ) {
      tail.text += normalized;
      if (!preserveScroll) {
        tail.preserveScroll = false;
      }
    } else {
      ptyInputQueue.push({
        agentId,
        tabId,
        inputPath,
        text: normalized,
        preserveScroll: Boolean(preserveScroll),
      });
    }
    await flushPtyInputQueue();
  }

  async function sendPtyInput(rawText) {
    if (!rawText) return;
    const target = currentTerminalTarget();
    if (!target) return;
    const inputPath = target.consoleEl.getAttribute("data-terminal-active-input-path") || "";
    if (!inputPath) return;
    await enqueuePtyWrite(target.agentId, target.tabId, inputPath, rawText, false);
  }

  async function sendPtyReply(agentId, tabId, rawText) {
    if (!agentId || !tabId || !rawText) return;
    const target = currentTerminalTarget();
    const activeInputPath =
      target &&
      target.agentId === agentId &&
      target.tabId === tabId &&
      target.consoleEl.getAttribute("data-terminal-active-input-path");
    const inputPath =
      activeInputPath ||
      `/api/agents/${encodeURIComponent(agentId)}/terminal/tabs/${encodeURIComponent(tabId)}/input`;
    await enqueuePtyWrite(agentId, tabId, inputPath, rawText, true);
  }

  const terminalLiveBusyAgents = new Map();

  function syncTerminalAgentPills() {
    for (const [agentId, isLit] of terminalLiveBusyAgents.entries()) {
      const escaped = cssEscape(agentId);
      for (const pill of $$(`.terminal__agent-pill[data-terminal-agent="${escaped}"]`)) {
        pill.toggleAttribute("data-lit", isLit);
      }
    }
  }

  async function refreshTerminal(opts = {}) {
    const dialog = terminalDialog();
    const consoleEl = terminalConsole();
    if (!dialog || !consoleEl) return false;
    const uiPath = dialog.getAttribute("data-terminal-ui-path") || "/ui/terminal";
    const prevAgent = consoleEl.getAttribute("data-terminal-agent") || "";
    const prevTab = consoleEl.getAttribute("data-terminal-active-tab") || "";
    const agent =
      opts.agent !== undefined
        ? opts.agent
        : prevAgent;
    if (opts.agent !== undefined && prevAgent && opts.agent !== prevAgent) {
      resetTerminalExecScrollState();
    }
    const tab =
      opts.tab !== undefined
        ? opts.tab
        : prevTab;
    if (
      (opts.agent !== undefined && prevAgent && opts.agent !== prevAgent) ||
      (opts.tab !== undefined && prevTab && opts.tab !== prevTab)
    ) {
      stopTerminalDrag();
      terminalSelection = null;
    }
    const notice = opts.notice || "";

    if (agent) {
      consoleEl.setAttribute("data-terminal-agent", agent);
    }
    if (tab) {
      consoleEl.setAttribute("data-terminal-active-tab", tab);
    }

    const params = new URLSearchParams();
    if (agent) params.set("agent", agent);
    if (tab) params.set("tab", tab);
    if (notice) params.set("notice", notice);

    const refreshSeq = ++terminalRefreshSeq;
    clearTerminalEmptyResync();
    if (typeof ensureEventsConnected === "function") ensureEventsConnected();
    consoleEl.setAttribute("data-pending", "");
    try {
      const frag = await getHtml(`${uiPath}?${params}`);
      if (refreshSeq !== terminalRefreshSeq) {
        return false;
      }
      const next = $("[data-terminal-console]", frag);
      const nextChrome = next ? $("[data-terminal-chrome]", next) : null;
      const nextTabsBar = next ? $("[data-terminal-tabs-bar]", next) : null;
      const nextDrawer = next ? $("[data-terminal-drawer]", next) : null;
      const chrome = $("[data-terminal-chrome]", consoleEl);
      const tabsBar = $("[data-terminal-tabs-bar]", consoleEl);
      const drawer = $("[data-terminal-drawer]", consoleEl);
      if (!next || !nextChrome || !chrome) {
        consoleEl.removeAttribute("data-pending");
        return false;
      }
      const tabsBarOutsideChrome = Boolean(
        tabsBar &&
        nextTabsBar &&
        typeof chrome.contains === "function" &&
        !chrome.contains(tabsBar) &&
        !(typeof nextChrome.contains === "function" && nextChrome.contains(nextTabsBar)),
      );
      const prevExecListTop =
        drawer && (!prevAgent || prevAgent === agent)
          ? $("[data-terminal-exec-list]", drawer)?.scrollTop ?? 0
          : 0;
      copyAttributes(next, consoleEl);
      chrome.replaceChildren(...Array.from(nextChrome.childNodes));
      if (tabsBarOutsideChrome) {
        copyAttributes(nextTabsBar, tabsBar);
        tabsBar.replaceChildren(...Array.from(nextTabsBar.childNodes));
      }
      if (drawer && nextDrawer) {
        copyAttributes(nextDrawer, drawer);
        drawer.replaceChildren(...Array.from(nextDrawer.childNodes));
        const nextExecList = $("[data-terminal-exec-list]", drawer);
        if (nextExecList && prevExecListTop > 0) {
          nextExecList.scrollTop = prevExecListTop;
        }
      }
      syncTerminalExecOutputs(consoleEl);
      requestAnimationFrame(() => syncTerminalExecOutputs(consoleEl));
      const nextFallback = $("[data-terminal-screen-fallback]", next);
      const fallback = $("[data-terminal-screen-fallback]", consoleEl);
      if (fallback && nextFallback) {
        fallback.replaceChildren(...Array.from(nextFallback.childNodes));
      }
      const activeAgent = consoleEl.getAttribute("data-terminal-agent") || "";
      const activeTab = consoleEl.getAttribute("data-terminal-active-tab") || "main";
      let activeScreen = null;
      if (activeAgent) {
        activeScreen = getOrSeedScreen(activeAgent, activeTab);
      }
      ensureTerminalResizeObserver();
      await syncTerminalDimensions();
      scheduleTerminalRender();
      if (activeAgent && activeScreen && !activeScreen.seeded && activeScreen.seq === 0) {
        const apiPath = consoleEl.getAttribute("data-terminal-api-path") || "";
        scheduleEmptyScreenResync(activeAgent, activeTab, apiPath);
      }
      syncTerminalAgentPills();
      syncMeridianToolStations();
      return true;
    } catch (failure) {
      if (refreshSeq === terminalRefreshSeq) {
        consoleEl.removeAttribute("data-pending");
      }
      console.warn("krewos:", failure);
      return false;
    }
  }

  function handleTerminalTabExited(agentId, tabId) {
    if (!agentId || !tabId) return;
    if (
      terminalDragOrigin &&
      terminalDragOrigin.agentId === agentId &&
      terminalDragOrigin.tabId === tabId
    ) {
      stopTerminalDrag();
    }
    if (
      terminalSelection &&
      terminalSelection.agentId === agentId &&
      terminalSelection.tabId === tabId
    ) {
      terminalSelection = null;
    }
    terminalScreens.delete(screenKey(agentId, tabId));
    const dialog = terminalDialog();
    const consoleEl = terminalConsole();
    if (!dialog || !dialog.open || !consoleEl) return;
    const currentAgent = consoleEl.getAttribute("data-terminal-agent") || "";
    if (currentAgent && currentAgent !== agentId) return;
    const groups = $$("[data-terminal-tab-group]:not([hidden])", consoleEl);
    const matchingGroup = groups.find(
      (g) => g.getAttribute("data-terminal-tab-id") === tabId,
    );
    if (!matchingGroup && groups.length > 0) {
      return;
    }
    if (groups.length <= 1) {
      if (matchingGroup) {
        matchingGroup.setAttribute("data-terminal-tab-buffer", "");
        matchingGroup.setAttribute("data-terminal-tab-seq", "0");
      }
      closeTerminalModal();
      return;
    }
    const activeTab = consoleEl.getAttribute("data-terminal-active-tab") || "main";
    if (activeTab === tabId) {
      const idx = groups.indexOf(matchingGroup);
      const neighbor =
        idx > 0 ? groups[idx - 1] : idx === 0 ? groups[1] || null : groups[0] || null;
      const nextTab = neighbor
        ? neighbor.getAttribute("data-terminal-tab-id") || "main"
        : "main";
      void refreshTerminal({ tab: nextTab }).then(() => {
        focusTerminalSink();
      });
    } else {
      void refreshTerminal({});
    }
  }

  function isAuxiliaryTerminalInput(el) {
    if (!(el instanceof Element)) return false;
    const sink = terminalKeySink();
    if (el === sink) return false;
    return el.matches("input, textarea, select, [contenteditable='true']");
  }

  function selectedTerminalDomText(dialog) {
    if (typeof window === "undefined" || typeof window.getSelection !== "function") return "";
    const sel = window.getSelection();
    if (!sel || sel.isCollapsed) return "";
    const text = typeof sel.toString === "function" ? sel.toString() : "";
    if (!text) return "";
    if (!dialog || typeof dialog.contains !== "function") return text;
    const anchor = sel.anchorNode;
    const focus = sel.focusNode;
    if ((anchor && dialog.contains(anchor)) || (focus && dialog.contains(focus))) {
      return text;
    }
    return "";
  }

  function clearTerminalDomSelection(dialog) {
    if (!selectedTerminalDomText(dialog)) return;
    const sel = window.getSelection();
    if (sel && typeof sel.removeAllRanges === "function") {
      sel.removeAllRanges();
    }
  }

  function focusTerminalSink() {
    const dialog = terminalDialog();
    if (!dialog || !dialog.open) return;
    const sink = terminalKeySink();
    if (sink && document.activeElement !== sink && !isAuxiliaryTerminalInput(document.activeElement)) {
      sink.focus({ preventScroll: true });
    }
    requestAnimationFrame(() => {
      const d = terminalDialog();
      const s = terminalKeySink();
      if (
        d &&
        d.open &&
        s &&
        document.activeElement !== s &&
        !isAuxiliaryTerminalInput(document.activeElement)
      ) {
        s.focus({ preventScroll: true });
      }
      scheduleTerminalRender();
    });
    scheduleTerminalRender();
  }

  async function openTerminalModal(opts = {}) {
    const dialog = terminalDialog();
    const consoleEl = terminalConsole();
    if (!dialog || !consoleEl) return;
    closeCreateMenu();
    closeOtherConsoles("[data-terminal-dialog]");
    if (typeof rememberMeridianToolPanel === "function") rememberMeridianToolPanel("terminal");
    const viewKind = cosmosData("data-view");
    const viewId = cosmosData("data-view-id");
    const litAgent =
      $(".terminal__agent-pill[data-lit]", consoleEl)?.getAttribute("data-terminal-agent") || "";
    const firstAgent =
      $(".terminal__agent-pill[data-terminal-agent]", consoleEl)?.getAttribute(
        "data-terminal-agent",
      ) || "";
    const currentAgent = consoleEl.getAttribute("data-terminal-agent") || "";
    const preferredAgent =
      opts.agent ||
      (viewKind === "intimate" && viewId ? viewId : litAgent || firstAgent || currentAgent);

    if (!dialog.open) {
      if (typeof dialog.showModal === "function") dialog.showModal();
      else dialog.setAttribute("open", "");
    }
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    focusTerminalSink();
    $("[data-circles-terminal]")?.setAttribute("data-tool-open", "");
    resetTerminalExecScrollState();

    if (opts.cwd !== undefined && preferredAgent) {
      const tabsPath = `/api/agents/${encodeURIComponent(preferredAgent)}/terminal/tabs`;
      const created = await postJson(tabsPath, {
        title: opts.cwd ? opts.cwd.split("/").pop() || "work" : "main",
        cwd: opts.cwd,
      });
      const nextTab =
        created.ok && created.json && typeof created.json.id === "string"
          ? created.json.id
          : undefined;
      await Promise.all([
        refreshTerminal({ agent: preferredAgent, tab: nextTab }),
        switchCosmosToAgent(preferredAgent),
      ]);
    } else {
      await Promise.all([
        refreshTerminal({ agent: preferredAgent, tab: opts.tab }),
        switchCosmosToAgent(preferredAgent),
      ]);
    }
    focusTerminalSink();
  }

  function closeTerminalModal(moveFocus = true) {
    clearTerminalEmptyResync();
    stopTerminalDrag();
    const dialog = terminalDialog();
    if (!dialog || !dialog.open) return;
    if (typeof dialog.close === "function") dialog.close();
    else dialog.removeAttribute("open");
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    $("[data-circles-terminal]")?.removeAttribute("data-tool-open");
    if (moveFocus) focusComposerMessage();
  }

  function translateKeyEventToAnsi(event, screenOrAppCursorKeys) {
    if (event.metaKey) return null;
    const isScreen = Boolean(screenOrAppCursorKeys && typeof screenOrAppCursorKeys === "object");
    const appCursorKeys = isScreen
      ? Boolean(screenOrAppCursorKeys.appCursorKeys)
      : Boolean(screenOrAppCursorKeys);
    const kittyFlags =
      isScreen && typeof screenOrAppCursorKeys.kittyKeyFlags === "function"
        ? screenOrAppCursorKeys.kittyKeyFlags()
        : 0;
    const modifyOtherKeys =
      isScreen && typeof screenOrAppCursorKeys.modifyOtherKeys === "number"
        ? screenOrAppCursorKeys.modifyOtherKeys
        : 0;

    if (event.key === "Enter") {
      const modMask =
        (event.shiftKey ? 1 : 0) | (event.altKey ? 2 : 0) | (event.ctrlKey ? 4 : 0);
      if (modMask === 0) {
        return (kittyFlags & 8) !== 0 ? `${CSI_INTRO}13u` : "\r";
      }
      if ((kittyFlags & 1) !== 0 || (kittyFlags & 8) !== 0) {
        return `${CSI_INTRO}13;${1 + modMask}u`;
      }
      if (modifyOtherKeys >= 1) {
        return `${CSI_INTRO}27;${1 + modMask};13~`;
      }
      if (event.altKey && !event.ctrlKey) {
        return "\x1b\r";
      }
      if (event.shiftKey || event.ctrlKey) {
        return "\n";
      }
      return "\r";
    }

    if (event.ctrlKey && !event.altKey) {
      const key = event.key.toLowerCase();
      if (key === "c") return "\x03";
      if (key === "d") return "\x04";
      if (key === "l") return "\x0c";
      if (key === "z") return "\x1a";
      if (key === "u") return "\x15";
      if (key === "k") return "\x0b";
      if (key === "w") return "\x17";
      if (key === "a") return "\x01";
      if (key === "e") return "\x05";
      if (key === "r") return "\x12";
      if (key.length === 1 && key >= "a" && key <= "z") {
        return String.fromCharCode(key.charCodeAt(0) - 96);
      }
      return null;
    }

    const prefix = appCursorKeys ? "\x1bO" : CSI_INTRO;
    switch (event.key) {
      case "Enter":
        return "\r";
      case "Backspace":
        return "\x7f";
      case "Tab":
        return event.shiftKey ? `${CSI_INTRO}Z` : "\t";
      case "Escape":
        return ESC_CHAR;
      case "ArrowUp":
        return `${prefix}A`;
      case "ArrowDown":
        return `${prefix}B`;
      case "ArrowRight":
        return `${prefix}C`;
      case "ArrowLeft":
        return `${prefix}D`;
      case "Home":
        return `${CSI_INTRO}H`;
      case "End":
        return `${CSI_INTRO}F`;
      case "Delete":
        return `${CSI_INTRO}3~`;
      case "PageUp":
        return `${CSI_INTRO}5~`;
      case "PageDown":
        return `${CSI_INTRO}6~`;
      default:
        break;
    }
    return null;
  }

  function terminalNowMs() {
    if (typeof performance !== "undefined" && typeof performance.now === "function") {
      return performance.now();
    }
    return Date.now();
  }

  function stopTerminalDragAutoScroll() {
    if (terminalDragScrollTimer && typeof clearInterval === "function") {
      clearInterval(terminalDragScrollTimer);
    }
    terminalDragScrollTimer = 0;
    terminalDragScrollDir = 0;
    terminalDragScrollLastTs = 0;
    terminalDragScrollCarry = 0;
  }

  function stopTerminalDrag() {
    stopTerminalDragAutoScroll();
    terminalDragging = false;
    terminalDragOrigin = null;
    terminalDragStartPx = null;
    terminalDragLastPx = null;
  }

  function canvasGeometry() {
    const canvas = terminalCanvas();
    const target = currentTerminalTarget();
    if (!canvas || !target) return null;
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    const rect = canvas.getBoundingClientRect();
    if (!rect) return null;
    const metrics = cellMetrics(ctx);
    const screen = getOrSeedScreen(target.agentId, target.tabId);
    const left = typeof rect.left === "number" ? rect.left : 0;
    const top = typeof rect.top === "number" ? rect.top : 0;
    const height =
      typeof rect.height === "number"
        ? rect.height
        : typeof rect.bottom === "number"
          ? rect.bottom - top
          : 0;
    const bottom = typeof rect.bottom === "number" ? rect.bottom : top + height;
    const contentTop = top + metrics.padY;
    const maxContentBottom = bottom - Math.min(metrics.padY, Math.floor(Math.max(0, height) / 4));
    const contentBottom = Math.max(
      contentTop + metrics.cellH,
      Math.min(maxContentBottom, contentTop + screen.rows * metrics.cellH),
    );
    const visibleBottomRow = Math.min(
      screen.rows - 1,
      Math.max(0, Math.floor((contentBottom - contentTop - 1) / metrics.cellH)),
    );
    return {
      canvas,
      target,
      screen,
      rect,
      metrics,
      left,
      top,
      bottom,
      contentTop,
      contentBottom,
      visibleBottomRow,
    };
  }

  function canvasCellCoordsFromPoint(clientX, clientY, clampEdgeCols = false) {
    const geom = canvasGeometry();
    if (!geom) return null;
    const { target, screen, metrics, left, contentTop, contentBottom, visibleBottomRow } = geom;
    let row;
    let col;
    if (clampEdgeCols && clientY < contentTop) {
      row = 0;
      col = 0;
    } else if (clampEdgeCols && clientY >= contentBottom) {
      row = visibleBottomRow;
      col = screen.cols - 1;
    } else {
      col = Math.max(
        0,
        Math.min(screen.cols - 1, Math.floor((clientX - left - metrics.padX) / metrics.cellW)),
      );
      row = Math.max(
        0,
        Math.min(visibleBottomRow, Math.floor((clientY - contentTop) / metrics.cellH)),
      );
    }
    return {
      agentId: target.agentId,
      tabId: target.tabId,
      useAlt: Boolean(screen.useAlt),
      row,
      col,
      line: screen.bufferLineForVisibleRow(row),
    };
  }

  function canvasCellCoords(event) {
    return canvasCellCoordsFromPoint(event.clientX, event.clientY, false);
  }

  function terminalDragScrollSpec(geom, clientY) {
    if (!geom || typeof clientY !== "number" || geom.screen.useAlt) {
      return { dir: 0, linesPerSec: 0 };
    }
    if (clientY < geom.contentTop) {
      const overshoot = geom.contentTop - clientY;
      const linesPerSec = Math.min(
        TERMINAL_DRAG_SCROLL_MAX_LPS,
        TERMINAL_DRAG_SCROLL_BASE_LPS + overshoot * TERMINAL_DRAG_SCROLL_GAIN_LPS_PER_PX,
      );
      return { dir: 1, linesPerSec };
    }
    if (clientY >= geom.contentBottom) {
      const overshoot = clientY - geom.contentBottom + 1;
      const linesPerSec = Math.min(
        TERMINAL_DRAG_SCROLL_MAX_LPS,
        TERMINAL_DRAG_SCROLL_BASE_LPS + overshoot * TERMINAL_DRAG_SCROLL_GAIN_LPS_PER_PX,
      );
      return { dir: -1, linesPerSec };
    }
    return { dir: 0, linesPerSec: 0 };
  }

  function canScrollTerminalInDir(screen, dir) {
    if (!screen || screen.useAlt || !dir) return false;
    if (dir > 0) return screen.scrollOffset < screen.maxScrollOffset();
    return screen.scrollOffset > 0;
  }

  function updateTerminalDragSelection(clientX, clientY) {
    if (!terminalDragging || !terminalDragOrigin) return false;
    const coords = canvasCellCoordsFromPoint(clientX, clientY, true);
    if (!coords) return false;
    if (
      coords.agentId !== terminalDragOrigin.agentId ||
      coords.tabId !== terminalDragOrigin.tabId ||
      coords.useAlt !== terminalDragOrigin.useAlt
    ) {
      stopTerminalDrag();
      return false;
    }
    terminalSelection = {
      agentId: terminalDragOrigin.agentId,
      tabId: terminalDragOrigin.tabId,
      useAlt: terminalDragOrigin.useAlt,
      start: { line: terminalDragOrigin.line, col: terminalDragOrigin.col },
      end: { line: coords.line, col: coords.col },
    };
    return true;
  }

  function stepTerminalDragAutoScroll() {
    const dialog = terminalDialog();
    if (
      !terminalDragging ||
      !terminalDragOrigin ||
      !terminalDragLastPx ||
      !dialog ||
      !dialog.open
    ) {
      stopTerminalDrag();
      return;
    }
    const geom = canvasGeometry();
    if (
      !geom ||
      geom.target.agentId !== terminalDragOrigin.agentId ||
      geom.target.tabId !== terminalDragOrigin.tabId ||
      Boolean(geom.screen.useAlt) !== terminalDragOrigin.useAlt
    ) {
      stopTerminalDrag();
      return;
    }
    const spec = terminalDragScrollSpec(geom, terminalDragLastPx.y);
    if (!spec.dir || !canScrollTerminalInDir(geom.screen, spec.dir)) {
      stopTerminalDragAutoScroll();
      return;
    }
    const now = terminalNowMs();
    const dt =
      terminalDragScrollLastTs > 0
        ? Math.min(100, Math.max(1, now - terminalDragScrollLastTs))
        : TERMINAL_DRAG_SCROLL_TICK_MS;
    terminalDragScrollLastTs = now;
    if (spec.dir !== terminalDragScrollDir) {
      terminalDragScrollDir = spec.dir;
      terminalDragScrollCarry = 0;
    }
    terminalDragScrollCarry += (spec.linesPerSec * dt) / 1000;
    const wholeLines = Math.floor(terminalDragScrollCarry);
    if (wholeLines <= 0) return;
    terminalDragScrollCarry -= wholeLines;
    const moved = geom.screen.scrollBy(spec.dir * wholeLines);
    if (moved !== 0) {
      updateTerminalDragSelection(terminalDragLastPx.x, terminalDragLastPx.y);
      scheduleTerminalRender();
    }
    if (!canScrollTerminalInDir(geom.screen, spec.dir)) {
      stopTerminalDragAutoScroll();
    }
  }

  function syncTerminalDragAutoScroll() {
    if (!terminalDragging || !terminalDragOrigin || !terminalDragLastPx) {
      stopTerminalDragAutoScroll();
      return;
    }
    const geom = canvasGeometry();
    if (!geom) {
      stopTerminalDragAutoScroll();
      return;
    }
    const spec = terminalDragScrollSpec(geom, terminalDragLastPx.y);
    if (!spec.dir || !canScrollTerminalInDir(geom.screen, spec.dir)) {
      stopTerminalDragAutoScroll();
      return;
    }
    if (spec.dir !== terminalDragScrollDir) {
      terminalDragScrollDir = spec.dir;
      terminalDragScrollCarry = 0;
    }
    if (!terminalDragScrollTimer && typeof setInterval === "function") {
      terminalDragScrollLastTs = terminalNowMs();
      terminalDragScrollTimer = setInterval(
        stepTerminalDragAutoScroll,
        TERMINAL_DRAG_SCROLL_TICK_MS,
      );
    }
  }

  function ensureTerminalResizeObserver() {
    const viewport = terminalViewport();
    if (!viewport || typeof ResizeObserver !== "function") return;
    if (!terminalResizeObserver) {
      terminalResizeObserver = new ResizeObserver(() => {
        syncTerminalDimensions();
      });
    }
    if (terminalObservedViewport !== viewport) {
      if (terminalObservedViewport) {
        terminalResizeObserver.unobserve(terminalObservedViewport);
      }
      terminalObservedViewport = viewport;
      terminalResizeObserver.observe(viewport);
    }
  }

  function wireTerminal() {
    ensureTerminalResizeObserver();
    syncTerminalExecOutputs();

    let suppressNextSinkInput = false;
    let suppressNextSinkInputTimer = 0;

    function clearSinkInputSuppression() {
      suppressNextSinkInput = false;
      if (suppressNextSinkInputTimer && typeof clearTimeout === "function") {
        clearTimeout(suppressNextSinkInputTimer);
      }
      suppressNextSinkInputTimer = 0;
    }

    function armSinkInputSuppression() {
      clearSinkInputSuppression();
      suppressNextSinkInput = true;
      if (typeof setTimeout === "function") {
        suppressNextSinkInputTimer = setTimeout(() => {
          suppressNextSinkInput = false;
          suppressNextSinkInputTimer = 0;
        }, 0);
      }
    }

    document.addEventListener(
      "close",
      (event) => {
        if (event.target instanceof Element && event.target.matches("[data-terminal-dialog]")) {
          stopTerminalDrag();
          $("[data-circles-terminal]")?.removeAttribute("data-tool-open");
          focusComposerMessage();
        }
      },
      true,
    );

    document.addEventListener("keydown", async (event) => {
      if (event.defaultPrevented) return;
      const isAltGr = isAltGraphEvent(event);
      if (
        (event.ctrlKey || event.metaKey) &&
        !event.altKey &&
        !event.shiftKey &&
        !isAltGr &&
        event.key === "`"
      ) {
        const dialog = terminalDialog();
        if (!dialog) return;
        event.preventDefault();
        if (dialog.open) closeTerminalModal();
        else await openTerminalModal({});
        return;
      }

      const dialog = terminalDialog();
      if (!dialog || !dialog.open) return;

      if (isAuxiliaryTerminalInput(document.activeElement)) return;
      if (
        event.key === "Escape" &&
        document.activeElement instanceof Element &&
        document.activeElement.closest(".terminal__header, .terminal__tabs")
      ) {
        return;
      }

      const sink = terminalKeySink();
      const sinkWasFocused = Boolean(sink && document.activeElement === sink);
      const domSelected = selectedTerminalDomText(dialog);
      if (domSelected) {
        if (
          event.key === "Control" ||
          event.key === "Meta" ||
          event.key === "Shift" ||
          event.key === "Alt"
        ) {
          return;
        }
        if ((event.ctrlKey || event.metaKey) && !isAltGr && event.key.toLowerCase() === "c") {
          if (!sinkWasFocused) {
            return;
          }
          if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
            event.preventDefault();
            try {
              await navigator.clipboard.writeText(domSelected);
            } catch (_) {
              // Clipboard write may require explicit permission.
            }
            return;
          }
        }
        clearTerminalDomSelection(dialog);
      }

      if (sink && !sinkWasFocused) {
        sink.focus({ preventScroll: true });
      }

      if (event.isComposing || event.keyCode === 229 || event.key === "Dead") {
        return;
      }

      if ((event.ctrlKey || event.metaKey) && !isAltGr && event.key.toLowerCase() === "c") {
        const target = currentTerminalTarget();
        const screen = target ? getOrSeedScreen(target.agentId, target.tabId) : null;
        const selected = selectedTerminalText(screen);
        if (selected && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          event.preventDefault();
          try {
            await navigator.clipboard.writeText(selected);
          } catch (_) {
            // Clipboard write may require explicit permission.
          }
          terminalSelection = null;
          scheduleTerminalRender();
          return;
        }
      }

      if ((event.ctrlKey || event.metaKey) && !isAltGr && event.key.toLowerCase() === "v") {
        clearSinkInputSuppression();
        return;
      }

      const target = currentTerminalTarget();
      const screen = target ? getOrSeedScreen(target.agentId, target.tabId) : null;
      const ansi = translateKeyEventToAnsi(event, screen);
      if (ansi !== null) {
        event.preventDefault();
        armSinkInputSuppression();
        if (sink) sink.value = "";
        terminalSelection = null;
        await sendPtyInput(ansi);
        return;
      }

      clearSinkInputSuppression();

      if (
        !sinkWasFocused &&
        event.key &&
        event.key.length === 1 &&
        !event.ctrlKey &&
        !event.altKey &&
        !event.metaKey
      ) {
        event.preventDefault();
        if (sink) sink.value = "";
        terminalSelection = null;
        await sendPtyInput(event.key);
      }
    });

    document.addEventListener("paste", async (event) => {
      clearSinkInputSuppression();
      const dialog = terminalDialog();
      if (!dialog || !dialog.open) return;
      if (isAuxiliaryTerminalInput(document.activeElement)) return;
      const rawText = event.clipboardData ? event.clipboardData.getData("text/plain") : "";
      const text = rawText.replace(/\r\n?/g, "\n");
      if (!text) return;
      event.preventDefault();
      terminalSelection = null;
      const target = currentTerminalTarget();
      const screen = target ? getOrSeedScreen(target.agentId, target.tabId) : null;
      if (screen && screen.bracketedPaste) {
        await sendPtyInput(`${CSI_INTRO}200~${text}${CSI_INTRO}201~`);
      } else {
        await sendPtyInput(text);
      }
    });

    document.addEventListener("compositionend", async (event) => {
      if (!(event.target instanceof HTMLTextAreaElement)) return;
      if (!event.target.matches("[data-terminal-key-sink]")) return;
      const val = event.target.value;
      event.target.value = "";
      if (val) {
        terminalSelection = null;
        await sendPtyInput(val);
      }
    });

    document.addEventListener("focusin", (event) => {
      if (!(event.target instanceof Element)) return;
      if (event.target.matches("[data-terminal-viewport]")) {
        focusTerminalSink();
        return;
      }
      if (event.target.matches("[data-terminal-key-sink]")) {
        scheduleTerminalRender();
      }
    });

    document.addEventListener("focusout", (event) => {
      if (event.target instanceof Element && event.target.matches("[data-terminal-key-sink]")) {
        scheduleTerminalRender();
      }
    });

    document.addEventListener("mousedown", (event) => {
      if (event.button !== 0) return;
      const target = event.target instanceof Element ? event.target : null;
      if (!target || !target.closest("[data-terminal-viewport]")) return;
      event.preventDefault();
      clearTerminalDomSelection(terminalDialog());
      stopTerminalDrag();
      const coords = canvasCellCoords(event);
      terminalSelection = null;
      terminalDragging = Boolean(coords);
      terminalDragOrigin = coords;
      terminalDragStartPx = { x: event.clientX, y: event.clientY };
      terminalDragLastPx = { x: event.clientX, y: event.clientY };
      scheduleTerminalRender();
      focusTerminalSink();
    });

    window.addEventListener("mousemove", (event) => {
      if (!terminalDragging || !terminalDragOrigin || !terminalDragStartPx) return;
      if (typeof event.buttons === "number" && (event.buttons & 1) === 0) {
        stopTerminalDrag();
        return;
      }
      terminalDragLastPx = { x: event.clientX, y: event.clientY };
      const dist = Math.hypot(
        event.clientX - terminalDragStartPx.x,
        event.clientY - terminalDragStartPx.y,
      );
      if (dist < 4 && !terminalSelection) return;
      if (updateTerminalDragSelection(event.clientX, event.clientY)) {
        scheduleTerminalRender();
        syncTerminalDragAutoScroll();
      }
    });

    window.addEventListener("mouseup", () => {
      stopTerminalDrag();
    });

    window.addEventListener("blur", () => {
      stopTerminalDrag();
    });

    document.addEventListener(
      "wheel",
      (event) => {
        const el = event.target instanceof Element ? event.target : null;
        if (!el || !el.closest("[data-terminal-viewport]")) return;
        const target = currentTerminalTarget();
        if (!target) return;
        const screen = getOrSeedScreen(target.agentId, target.tabId);
        if (screen.useAlt) return;
        const deltaLines = event.deltaY < 0 ? 3 : -3;
        screen.scrollBy(deltaLines);
        if (terminalDragging && terminalDragOrigin && terminalDragLastPx) {
          updateTerminalDragSelection(terminalDragLastPx.x, terminalDragLastPx.y);
          syncTerminalDragAutoScroll();
        }
        scheduleTerminalRender();
      },
      { passive: true },
    );

    document.addEventListener("dblclick", (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;
      if (target.closest("[data-terminal-viewport]")) {
        const coords = canvasCellCoords(event);
        const curr = currentTerminalTarget();
        if (coords && curr) {
          const screen = getOrSeedScreen(curr.agentId, curr.tabId);
          const rows = screen.visibleRows();
          const row = rows[coords.row];
          const lastCol = rowLastContentCol(row);
          if (row && lastCol >= 0 && coords.col <= lastCol) {
            const isWordChar = (ch) => /[A-Za-z0-9_./~$-]/.test(ch || "");
            if (isWordChar(row[coords.col]?.ch)) {
              let startCol = coords.col;
              let endCol = coords.col;
              while (startCol > 0 && isWordChar(row[startCol - 1]?.ch)) startCol -= 1;
              while (endCol < lastCol && isWordChar(row[endCol + 1]?.ch)) endCol += 1;
              terminalSelection = {
                agentId: curr.agentId,
                tabId: curr.tabId,
                useAlt: Boolean(screen.useAlt),
                start: { line: coords.line, col: startCol },
                end: { line: coords.line, col: endCol },
                singleCell: true,
              };
              scheduleTerminalRender();
            }
          }
        }
        focusTerminalSink();
      }
    });

    document.addEventListener("beforeinput", (event) => {
      if (
        event.target instanceof HTMLTextAreaElement &&
        event.target.matches("[data-terminal-key-sink]") &&
        (suppressNextSinkInput ||
          event.inputType === "insertLineBreak" ||
          event.inputType === "insertParagraph")
      ) {
        event.preventDefault();
      }
    });

    document.addEventListener("input", async (event) => {
      if (
        event.target instanceof HTMLTextAreaElement &&
        event.target.matches("[data-terminal-key-sink]")
      ) {
        if (event.isComposing) return;
        const val = event.target.value;
        event.target.value = "";
        if (
          suppressNextSinkInput ||
          event.inputType === "insertLineBreak" ||
          event.inputType === "insertParagraph"
        ) {
          clearSinkInputSuppression();
          return;
        }
        if (val) {
          terminalSelection = null;
          await sendPtyInput(val);
        }
      }
    });

    document.addEventListener("click", async (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;

      if (target.closest("[data-circles-terminal]")) {
        event.preventDefault();
        const dialog = terminalDialog();
        if (dialog && dialog.open) closeTerminalModal();
        else await openTerminalModal({});
        return;
      }

      const liveToolPill = target.closest(".utterance--live .utterance__tool-name");
      if (liveToolPill) {
        const toolText = (liveToolPill.textContent || "").trim();
        if (
          liveToolPill.getAttribute("data-tool-console") === "terminal" ||
          toolText === "shell_exec" ||
          toolText === "terminal"
        ) {
          const article = liveToolPill.closest("article[data-assistant-agent-id]");
          const agent = article ? article.getAttribute("data-assistant-agent-id") || "" : "";
          event.preventDefault();
          await openTerminalModal({ agent });
          return;
        }
      }

      const dialog = terminalDialog();
      if (!dialog || !dialog.open) return;

      const wasBackdrop =
        typeof isDialogBackdropClick === "function"
          ? isDialogBackdropClick(event, dialog)
          : target === dialog;
      if (wasBackdrop || target.closest("[data-terminal-close]")) {
        event.preventDefault();
        closeTerminalModal(!wasBackdrop);
        if (wasBackdrop) {
          forwardMeridianBackdropClick(event, "[data-circles-terminal]");
          focusComposerMessage();
        }
        return;
      }

      const agentBtn = target.closest(".terminal__agent-pill[data-terminal-agent]");
      if (agentBtn) {
        event.preventDefault();
        const nextAgent = agentBtn.getAttribute("data-terminal-agent") || "";
        resetTerminalExecScrollState();
        await Promise.all([
          refreshTerminal({ agent: nextAgent, tab: "main" }),
          switchCosmosToAgent(nextAgent),
        ]);
        focusTerminalSink();
        return;
      }

      const tabBtn = target.closest("button[data-terminal-tab]");
      if (tabBtn) {
        event.preventDefault();
        const nextTab = tabBtn.getAttribute("data-terminal-tab") || "main";
        await refreshTerminal({ tab: nextTab });
        focusTerminalSink();
        return;
      }

      if (target.closest("[data-terminal-tab-new]")) {
        event.preventDefault();
        const consoleEl = terminalConsole();
        const tabsPath = consoleEl ? consoleEl.getAttribute("data-terminal-tabs-path") || "" : "";
        if (!tabsPath) return;
        const reply = await postJson(tabsPath, {});
        const nextTab =
          reply.ok && reply.json && typeof reply.json.id === "string" ? reply.json.id : undefined;
        if (nextTab && consoleEl) {
          consoleEl.setAttribute("data-terminal-active-tab", nextTab);
          const agentId = consoleEl.getAttribute("data-terminal-agent") || "";
          if (agentId && reply.json && typeof reply.json.buffer_b64 === "string" && reply.json.buffer_b64) {
            const existing = terminalScreens.get(screenKey(agentId, nextTab));
            const nextSeq = reply.json.seq || 0;
            if (!existing || nextSeq > existing.seq || !existing.seeded) {
              seedScreenFromBuffer(agentId, nextTab, nextSeq, reply.json.buffer_b64);
            }
          }
        }
        const notice =
          !reply.ok && reply.json && typeof reply.json.detail === "string"
            ? reply.json.detail
            : "";
        await refreshTerminal({ tab: nextTab, notice });
        focusTerminalSink();
        return;
      }

      const killBtn = target.closest("button[data-terminal-exec-kill]");
      if (killBtn) {
        event.preventDefault();
        const killPath = killBtn.getAttribute("data-terminal-exec-kill-path") || "";
        if (killPath) {
          await postJson(killPath, {});
          await refreshTerminal({});
        }
        focusTerminalSink();
        return;
      }

      const rerunBtn = target.closest("button[data-terminal-exec-rerun]");
      if (rerunBtn) {
        event.preventDefault();
        const cmd = rerunBtn.getAttribute("data-terminal-exec-rerun") || "";
        if (cmd) {
          await sendPtyInput(`${cmd}\r`);
          focusTerminalSink();
        }
        return;
      }

      const copyBtn = target.closest("button[data-terminal-exec-copy]");
      if (copyBtn) {
        event.preventDefault();
        const raw = copyBtn.getAttribute("data-terminal-exec-raw") || "";
        if (raw && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          try {
            await navigator.clipboard.writeText(raw);
            copyBtn.setAttribute("data-copied", "");
          } catch (_) {
            // Clipboard permission may be restricted.
          }
        }
        focusTerminalSink();
        return;
      }

      if (
        target.closest("[data-terminal-dialog]") &&
        !isAuxiliaryTerminalInput(target) &&
        !selectedTerminalDomText(dialog)
      ) {
        focusTerminalSink();
      }
    });

    onEvent("presence.changed", (event) => {
      if (!event || typeof event.agent_id !== "string") return;
      const name = typeof event.tool_name === "string" ? event.tool_name.trim() : "";
      terminalLiveBusyAgents.set(event.agent_id, name === "terminal" || name === "shell_exec");
      syncTerminalAgentPills();
    });

    function resyncTerminalAfterEventsGap() {
      clearTerminalEmptyResync();
      stopTerminalDrag();
      terminalSelection = null;
      terminalScreens.clear();
      const dialog = terminalDialog();
      if (dialog && dialog.open) {
        void refreshTerminal({});
      }
    }

    if (typeof onEventsReconnected === "function") {
      onEventsReconnected(resyncTerminalAfterEventsGap);
    }
    onEvent("events.resync_required", resyncTerminalAfterEventsGap);

    onEvent("terminal.updated", (event) => {
      if (!event || typeof event.agent_id !== "string") return;
      if (event.status === "pty_output" && typeof event.tab_id === "string" && event.chunk_b64) {
        clearTerminalEmptyResync(screenKey(event.agent_id, event.tab_id));
        const screen = getOrSeedScreen(event.agent_id, event.tab_id);
        if (typeof event.seq === "number" && event.seq <= screen.seq) {
          return;
        }
        screen.feedBase64(event.chunk_b64, {
          onReply: (reply) => {
            void sendPtyReply(event.agent_id, event.tab_id, reply);
          },
        });
        if (typeof event.seq === "number") {
          screen.seq = event.seq;
          if (!screen.seeded) {
            screen.unseededChunks.push({ seq: event.seq, b64: event.chunk_b64 });
            if (screen.unseededChunks.length > 64) {
              screen.unseededChunks.shift();
            }
          }
        }
        const curr = currentTerminalTarget();
        if (curr && curr.agentId === event.agent_id && curr.tabId === event.tab_id) {
          scheduleTerminalRender();
        }
        return;
      }
      const dialog = terminalDialog();
      const consoleEl = terminalConsole();
      if (dialog && dialog.open && consoleEl) {
        const currentAgent = consoleEl.getAttribute("data-terminal-agent") || "";
        if (!currentAgent || currentAgent === event.agent_id) {
          if (
            event.status === "exec_output" &&
            typeof event.exec_id === "string" &&
            event.chunk_b64
          ) {
            appendExecOutputChunk(consoleEl, event.exec_id, event.chunk_b64);
          }
          if (event.status === "tab_opened" && typeof event.tab_id === "string") {
            const activeTab = consoleEl.getAttribute("data-terminal-active-tab") || "main";
            if (
              typeof consoleEl.hasAttribute === "function" &&
              consoleEl.hasAttribute("data-pending") &&
              activeTab === event.tab_id
            ) {
              return;
            }
            void refreshTerminal({ agent: event.agent_id, tab: event.tab_id }).then(() => {
              focusTerminalSink();
            });
            return;
          }
          if (
            (event.status === "tab_closed" || event.status === "tab_exited") &&
            typeof event.tab_id === "string"
          ) {
            handleTerminalTabExited(event.agent_id, event.tab_id);
            return;
          }
          refreshTerminal({});
        }
      }
    });

    if (document.fonts && typeof document.fonts.load === "function") {
      document.fonts
        .load('14px "Iosevka Term"')
        .then(() => {
          const dialog = terminalDialog();
          if (dialog && dialog.open) {
            void syncTerminalDimensions();
          }
        })
        .catch(() => {});
    }
  }
