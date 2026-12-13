// NextRS bootstrap, part 3: the Node.js built-ins Next.js route handlers
// use, and a CommonJS loader.
//
// Sources, in order of preference:
//   * vendored npm implementations (node-polyfills.js): buffer, events,
//     readable-stream (Node's own streams, published by the Node.js
//     streams WG), string_decoder, path-browserify (Node's path.posix);
//   * Web APIs from deno_web, re-exported under their Node module names;
//   * NextRS-owned code below, kept to what the tested routes need.
//
// Rules: unsupported functionality throws NextRSUnsupportedError (or a
// Node-style error such as EROFS for writes); missing members of
// implemented modules are reported as diagnostics. Nothing fabricates a
// successful result.
"use strict";

((globalThis) => {
  const internal = globalThis.__nextrsInternal;
  const { core, ops, boot, unsupported, NextRSUnsupportedError } = internal;
  const vendor = globalThis.__nextrsVendor;
  delete globalThis.__nextrsVendor;
  // The exported members of Node.js's own modules for those NextRS does
  // not implement or implements in part (node-shapes.js, generated from
  // the Node.js version NextRS reports). Parsed on first use.
  const shapesJson = globalThis.__nextrsNodeShapesJson;
  delete globalThis.__nextrsNodeShapesJson;
  let shapesTable;
  const shapesData = () => (shapesTable ??= JSON.parse(shapesJson));
  const shapeOf = (name) => shapesData().shapes[name];

  const { Buffer } = vendor.buffer;
  const EventEmitter = vendor.events;
  const path = vendor.path;
  const stream = vendor.stream;

  // process becomes an EventEmitter, as in Node.
  Object.setPrototypeOf(process, EventEmitter.prototype);
  EventEmitter.call(process);
  Object.defineProperty(globalThis, "Buffer", { value: Buffer, writable: true, configurable: true });

  // --- Buffer: UTF-8 through the native encoder and decoder ------------
  // buffer@6 encodes a string by pushing every byte onto a JavaScript
  // array (twice per Buffer.from: once to size the buffer, once to write
  // it) and decodes through an array of code points. Server rendering
  // converts every HTML and RSC chunk this way, which made it one of the
  // hottest JavaScript functions in NextRS's profiles (Phase 3A). UTF-8
  // goes to V8's encoder (TextEncoder) and deno_web's native decoder
  // instead, which also follow Node where buffer@6 does not: a write cut
  // short stores whole characters only, and an invalid sequence decodes to
  // one U+FFFD per maximal subpart. tests/buffer_utf8.rs holds the result
  // to Node's. Other encodings keep buffer@6's code. Argument handling
  // below mirrors buffer@6 (fromString, byteLength, write, slowToString).
  {
    const encoder = new TextEncoder();
    const decoder = new TextDecoder("utf-8", { ignoreBOM: true });
    const proto = Buffer.prototype;
    const utf8Name = (encoding) => {
      if (encoding === "utf8" || encoding === "utf-8") return true;
      if (typeof encoding !== "string") return false;
      const lower = encoding.toLowerCase();
      return lower === "utf8" || lower === "utf-8";
    };
    // Bytes of `string` in UTF-8, without encoding it: a lone surrogate
    // becomes U+FFFD (3 bytes), as the encoder writes it. V8 counts (as in
    // Node); a JavaScript loop here cost Next.js half its CPU on large
    // cached pages (Content-Length of the whole HTML).
    const utf8Length = ops.op_nextrs_utf8_length;
    const decode = (buf, start, end) =>
      decoder.decode(
        start === 0 && end === buf.length ? buf : new Uint8Array(buf.buffer, buf.byteOffset + start, end - start),
      );

    // fromString: a missing, non-string or empty encoding means UTF-8.
    const vendorFrom = Buffer.from;
    Buffer.from = function from(value, encodingOrOffset, length) {
      if (
        typeof value === "string" &&
        (typeof encodingOrOffset !== "string" || encodingOrOffset === "" || utf8Name(encodingOrOffset))
      ) {
        const bytes = encoder.encode(value);
        Object.setPrototypeOf(bytes, proto);
        return bytes;
      }
      return vendorFrom.call(Buffer, value, encodingOrOffset, length);
    };

    // byteLength falls back to UTF-8 for an unknown encoding; only the
    // named and default cases are taken here.
    const vendorByteLength = Buffer.byteLength;
    Buffer.byteLength = function byteLength(string, encoding) {
      if (typeof string === "string" && arguments.length < 3 && (encoding === undefined || utf8Name(encoding))) {
        return utf8Length(string);
      }
      return vendorByteLength.apply(Buffer, arguments);
    };

    const vendorWrite = proto.write;
    proto.write = function write(string, offset, length, encoding) {
      if (offset === undefined) {
        encoding = "utf8";
        length = this.length;
        offset = 0;
      } else if (length === undefined && typeof offset === "string") {
        encoding = offset;
        length = this.length;
        offset = 0;
      } else if (isFinite(offset)) {
        offset = offset >>> 0;
        if (isFinite(length)) {
          length = length >>> 0;
          if (encoding === undefined) encoding = "utf8";
        } else {
          encoding = length;
          length = undefined;
        }
      } else {
        return vendorWrite.apply(this, arguments);
      }
      if (encoding && !utf8Name(encoding)) return vendorWrite.apply(this, arguments);
      const remaining = this.length - offset;
      if (length === undefined || length > remaining) length = remaining;
      if ((string.length > 0 && (length < 0 || offset < 0)) || offset > this.length) {
        throw new RangeError("Attempt to write outside buffer bounds");
      }
      if (length <= 0) return 0;
      return encoder.encodeInto(string, new Uint8Array(this.buffer, this.byteOffset + offset, length)).written;
    };

    const vendorToString = proto.toString;
    proto.toString = function toString(encoding, start, end) {
      const length = this.length;
      if (arguments.length === 0) return length === 0 ? "" : decode(this, 0, length);
      if (encoding && !utf8Name(encoding)) return vendorToString.apply(this, arguments);
      if (length === 0) return "";
      if (start === undefined || start < 0) start = 0;
      if (start > length) return "";
      if (end === undefined || end > length) end = length;
      if (end <= 0) return "";
      end >>>= 0;
      start >>>= 0;
      if (end <= start) return "";
      return decode(this, start, end);
    };
    proto.toLocaleString = proto.toString;

    // string_decoder's UTF-8 mode: Node's StringDecoder decodes as a
    // streaming WHATWG decoder does (checked in Node 24 over 250 000 random
    // chunkings), so it gets one; the vendored heuristics for characters
    // cut at a chunk boundary only matched Node together with buffer@6's
    // one-U+FFFD-per-byte decoding. Patched on the shared prototype, which
    // readable-stream's captured constructor uses too. Other encodings keep
    // the vendored code (their decoders set their own `end`).
    const StringDecoder = vendor.string_decoder.StringDecoder;
    const utf8Stream = Symbol("nextrs.utf8Stream");
    const streamOf = (sd) => (sd[utf8Stream] ??= new TextDecoder("utf-8", { ignoreBOM: true }));
    const vendorDecoderWrite = StringDecoder.prototype.write;
    StringDecoder.prototype.write = function write(buf) {
      if (this.encoding !== "utf8") return vendorDecoderWrite.call(this, buf);
      if (typeof buf === "string") return buf;
      return streamOf(this).decode(buf, { stream: true });
    };
    const vendorDecoderEnd = StringDecoder.prototype.end;
    StringDecoder.prototype.end = function end(buf) {
      if (this.encoding !== "utf8") return vendorDecoderEnd.call(this, buf);
      const head = buf === undefined || buf.length === 0 ? "" : this.write(buf);
      return head + streamOf(this).decode();
    };
  }

  // --- Buffer: base64 through deno_web's native (simdutf) codec --------
  // buffer@6 decodes base64 in JavaScript, twice per Buffer.from (byteLength
  // decodes the whole string to size the buffer), after a regular
  // expression pass that strips invalid characters; it encodes through an
  // array of 3-byte groups. NextRS's cache stores RSC and ISR payloads as
  // base64, so every cache hit decoded them this way (Phase 3A: the hottest
  // JavaScript on an ISR hit under moderate load). Decoding goes to
  // simdutf's strict decoder first: it accepts the standard alphabet with
  // ASCII whitespace and optional final padding, for which Node (which
  // skips whitespace) produces the same bytes. What it refuses (Node
  // ignores invalid characters, accepts the URL-safe alphabet, stops at
  // padding and reads a character beyond U+00FF by its low byte) goes to
  // buffer@6's decoder, low bytes first. No validation pass up front: a
  // regular expression check cost as much as the decode it guarded.
  // tests/buffer_base64.rs holds the results to Node's. byteLength follows
  // Node's formula (base64ByteLength), not a decode. Argument handling
  // mirrors buffer@6.
  {
    const proto = Buffer.prototype;
    const { op_base64_decode, op_base64_encode_from_buffer } = ops;
    const base64Name = (encoding) => encoding === "base64" || (typeof encoding === "string" && encoding.toLowerCase() === "base64");

    // Node's decoder reads a character beyond U+00FF by its low byte (so
    // "Ł", U+0141, counts as "A"); buffer@6 drops it as invalid.
    const wide = /[^\x00-\xff]/;
    const lowBytes = (s) => (wide.test(s) ? s.replace(/[^\x00-\xff]/g, (c) => String.fromCharCode(c.charCodeAt(0) & 0xff)) : s);

    const vendorFrom = Buffer.from;
    Buffer.from = function from(value, encodingOrOffset, length) {
      if (typeof value === "string" && base64Name(encodingOrOffset)) {
        let bytes;
        try {
          bytes = op_base64_decode(value);
        } catch {
          return vendorFrom.call(Buffer, lowBytes(value), encodingOrOffset, length);
        }
        Object.setPrototypeOf(bytes, proto);
        return bytes;
      }
      return vendorFrom.call(Buffer, value, encodingOrOffset, length);
    };

    const vendorByteLength = Buffer.byteLength;
    Buffer.byteLength = function byteLength(string, encoding) {
      if (typeof string === "string" && arguments.length < 3 && base64Name(encoding)) {
        let bytes = string.length;
        if (bytes > 0 && string.charCodeAt(bytes - 1) === 0x3d) bytes--;
        if (bytes > 1 && string.charCodeAt(bytes - 1) === 0x3d) bytes--;
        return (bytes * 3) >>> 2;
      }
      return vendorByteLength.apply(Buffer, arguments);
    };

    // write keeps buffer@6's decoder; only the low-byte reading is added
    // (the encoding is the second, third or fourth argument).
    const vendorWrite = proto.write;
    proto.write = function write(string, offset, length, encoding) {
      if (typeof string === "string" && (base64Name(offset) || base64Name(length) || base64Name(encoding))) {
        const args = [...arguments];
        args[0] = lowBytes(string);
        return vendorWrite.apply(this, args);
      }
      return vendorWrite.apply(this, arguments);
    };

    const vendorToString = proto.toString;
    proto.toString = function toString(encoding, start, end) {
      if (!base64Name(encoding)) return vendorToString.apply(this, arguments);
      const length = this.length;
      if (length === 0) return "";
      if (start === undefined || start < 0) start = 0;
      if (start > length) return "";
      if (end === undefined || end > length) end = length;
      if (end <= 0) return "";
      end >>>= 0;
      start >>>= 0;
      if (end <= start) return "";
      return op_base64_encode_from_buffer(this, start, end - start);
    };
    proto.toLocaleString = proto.toString;
  }

  // --- Buffer: base64url (Node >= 15) is missing from buffer@6 ---------
  {
    const toBase64 = (s) => s.replace(/-/g, "+").replace(/_/g, "/");
    const originalFrom = Buffer.from;
    Buffer.from = function from(value, encodingOrOffset, length) {
      if (typeof value === "string" && encodingOrOffset === "base64url") {
        return originalFrom.call(Buffer, toBase64(value), "base64");
      }
      return originalFrom.call(Buffer, value, encodingOrOffset, length);
    };
    const originalToString = Buffer.prototype.toString;
    Buffer.prototype.toString = function toString(encoding, start, end) {
      if (encoding === "base64url") {
        return originalToString
          .call(this, "base64", start, end)
          .replace(/\+/g, "-")
          .replace(/\//g, "_")
          .replace(/=+$/, "");
      }
      return originalToString.call(this, encoding, start, end);
    };
    const originalByteLength = Buffer.byteLength;
    Buffer.byteLength = function byteLength(value, encoding) {
      if (typeof value === "string" && encoding === "base64url") {
        return originalByteLength.call(Buffer, toBase64(value), "base64");
      }
      return originalByteLength.call(Buffer, value, encoding);
    };
    const originalIsEncoding = Buffer.isEncoding;
    Buffer.isEncoding = (encoding) => encoding === "base64url" || originalIsEncoding(encoding);

    // Node's per-encoding slice methods (undocumented, but busboy, which
    // Next.js uses to parse multipart Server Action bodies, calls them).
    // Node defaults start to 0 and end to the length, and clamps them.
    for (const encoding of ["latin1", "ascii", "utf8", "hex", "base64", "ucs2", "utf16le"]) {
      const name = `${encoding}Slice`;
      if (typeof Buffer.prototype[name] === "function") continue;
      Object.defineProperty(Buffer.prototype, name, {
        value: function slice(start = 0, end = this.length) {
          return originalToString.call(this, encoding, start, end);
        },
        writable: true,
        configurable: true,
      });
    }

    // Node accepts any Uint8Array as the search value; buffer@6 only Buffers.
    for (const name of ["indexOf", "lastIndexOf", "includes"]) {
      const original = Buffer.prototype[name];
      Buffer.prototype[name] = function search(value, byteOffset, encoding) {
        if (value instanceof Uint8Array && !Buffer.isBuffer(value)) {
          value = Buffer.from(value.buffer, value.byteOffset, value.byteLength);
        }
        return original.call(this, value, byteOffset, encoding);
      };
    }
  }

  const fatalUtf8 = new TextDecoder("utf-8", { fatal: true });
  function isUtf8(input) {
    try {
      fatalUtf8.decode(input);
      return true;
    } catch {
      return false;
    }
  }
  const isAscii = (input) => new Uint8Array(input.buffer ?? input, input.byteOffset ?? 0, input.byteLength).every((b) => b < 0x80);

  // --- diagnostics for missing members --------------------------------
  const reported = new Set();
  // Set while an ES module facade reads a built-in's exports (esmHook):
  // importing a module is not a use of every member it lacks.
  let quietMembers = false;
  const IGNORED_MEMBERS = new Set(["__esModule", "default", "then", "toJSON", "constructor", "inspect"]);

  const traced = new Set();
  function trace(member) {
    if (boot.traceNodeApi && !traced.has(member)) {
      traced.add(member);
      ops.op_nextrs_diagnostic("node-api-access", member);
    }
  }

  function strict(name, target) {
    return new Proxy(target, {
      get(object, key, receiver) {
        if (typeof key !== "symbol") trace(`node:${name}.${key}`);
        if (typeof key === "symbol" || key in object) return Reflect.get(object, key, receiver);
        const member = `node:${name}.${key}`;
        if (!quietMembers && !IGNORED_MEMBERS.has(key) && !reported.has(member)) {
          reported.add(member);
          ops.op_nextrs_diagnostic("missing-member", `${member} is not implemented (read as undefined)`);
        }
        return undefined;
      },
    });
  }

  // Pass-through modules are only wrapped while tracing, so normal runs
  // see the vendored objects themselves.
  function observed(name, target) {
    if (!boot.traceNodeApi) return target;
    return new Proxy(target, {
      get(object, key, receiver) {
        if (typeof key !== "symbol") trace(`node:${name}.${key}`);
        return Reflect.get(object, key, receiver);
      },
    });
  }

  // Modules NextRS does not implement: requiring them works (Next requires
  // some eagerly), and the module has Node's shape. The members Node
  // exports exist: functions and classes throw NextRSUnsupportedError when
  // called or constructed, constants carry Node's values, object members
  // are shaped the same way, and large data NextRS does not provide
  // throws when read. Any other name reads as undefined, as in Node. So
  // feature detection sees Node's API (`typeof http.request`), and every
  // use that needs the missing implementation fails loudly.
  function shapedMember(path, key, member) {
    switch (member.kind) {
      case "function":
      case "class": {
        const fn = function () {
          return unsupported(`node:${path}`, key);
        };
        Object.defineProperty(fn, "name", { value: key });
        return { value: fn };
      }
      case "value":
        return { value: structuredClone(member.value) };
      case "object":
        return { value: shapedObject(`${path}.${key}`, member.members) };
      default:
        return {
          get() {
            return unsupported(`node:${path}`, key);
          },
        };
    }
  }
  function shapedObject(path, members, callable = false) {
    const out = callable
      ? function () {
          return unsupported(`node:${path}`);
        }
      : {};
    for (const [key, member] of Object.entries(members)) {
      const { value, get } = shapedMember(path, key, member);
      Object.defineProperty(out, key, get ? { get, enumerable: true, configurable: true } : { value, enumerable: true, writable: true, configurable: true });
    }
    return out;
  }
  function unsupportedModule(name) {
    const shape = shapeOf(name);
    if (!shape) throw new TypeError(`no Node.js shape for node:${name}`);
    return observed(name, shapedObject(name, shape, shapesData().callable.includes(name)));
  }

  // --- errors -----------------------------------------------------------
  const ERRNO = { ENOENT: -2, EACCES: -13, EISDIR: -21, ENOTDIR: -20, EROFS: -30, EIO: -5 };

  function nodeError(message, extra) {
    const error = new Error(message);
    Object.assign(error, extra);
    Error.captureStackTrace?.(error, nodeError);
    return error;
  }

  // Op errors arrive as "CODE: reason, syscall 'path'".
  function translateFsError(error, syscall, file) {
    const message = String(error?.message ?? error);
    const code = /^([A-Z]+):/.exec(message)?.[1];
    if (!code || !(code in ERRNO)) return error;
    return nodeError(message, { code, errno: ERRNO[code], syscall, path: file });
  }

  function readOnly(syscall, file) {
    const error = nodeError(`EROFS: read-only file system (NextRS grants no write access), ${syscall} '${file}'`, {
      code: "EROFS",
      errno: ERRNO.EROFS,
      syscall,
      path: file,
    });
    ops.op_nextrs_diagnostic("fs-write-denied", error.message);
    return error;
  }

  // --- fs (read-only) -------------------------------------------------
  function toPath(file) {
    if (file instanceof URL) {
      if (file.protocol !== "file:") throw new TypeError("The URL must be of scheme file");
      return decodeURIComponent(file.pathname);
    }
    if (file instanceof Uint8Array) return new TextDecoder().decode(file);
    if (typeof file !== "string") {
      const error = new TypeError(`The "path" argument must be of type string. Received ${typeof file}`);
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    return path.resolve(boot.projectDir, file);
  }

  function readBytes(file) {
    try {
      return ops.op_nextrs_fs_read(file);
    } catch (error) {
      throw translateFsError(error, "open", file);
    }
  }

  function statOrNull(file) {
    try {
      return ops.op_nextrs_fs_stat(file);
    } catch (error) {
      throw translateFsError(error, "stat", file);
    }
  }

  class Stats {
    constructor(info) {
      this.size = info.size;
      this.mode = info.mode;
      this.mtimeMs = info.mtimeMs;
      this.atimeMs = info.mtimeMs;
      this.ctimeMs = info.mtimeMs;
      this.birthtimeMs = info.mtimeMs;
      this.mtime = new Date(info.mtimeMs);
      this.atime = this.mtime;
      this.ctime = this.mtime;
      this.birthtime = this.mtime;
      this.nlink = 1;
      this.blksize = 4096;
      this.blocks = Math.ceil(info.size / 512);
      Object.defineProperty(this, "kind", { value: info.kind });
    }
    isFile() { return this.kind === "file"; }
    isDirectory() { return this.kind === "dir"; }
    // The sandbox resolves symlinks before answering.
    isSymbolicLink() { return false; }
    isFIFO() { return false; }
    isSocket() { return false; }
    isBlockDevice() { return false; }
    isCharacterDevice() { return false; }
  }

  class Dirent {
    constructor(name, parentPath, isDir) {
      this.name = name;
      this.parentPath = parentPath;
      this.path = parentPath;
      Object.defineProperty(this, "dir", { value: isDir });
    }
    isFile() { return !this.dir; }
    isDirectory() { return this.dir; }
    isSymbolicLink() { return false; }
    isFIFO() { return false; }
    isSocket() { return false; }
    isBlockDevice() { return false; }
    isCharacterDevice() { return false; }
  }

  const encodingOf = (options) => (typeof options === "string" ? options : options?.encoding ?? null);

  const fsSync = {
    readFileSync(file, options) {
      if (typeof file === "number") return unsupported("node:fs", "readFileSync", "file descriptors");
      const bytes = Buffer.from(readBytes(toPath(file)));
      const encoding = encodingOf(options);
      return encoding ? bytes.toString(encoding) : bytes;
    },
    existsSync(file) {
      try {
        return statOrNull(toPath(file)) !== null;
      } catch {
        return false;
      }
    },
    statSync(file, options) {
      const resolved = toPath(file);
      const info = statOrNull(resolved);
      if (info === null) {
        if (options?.throwIfNoEntry === false) return undefined;
        throw nodeError(`ENOENT: no such file or directory, stat '${resolved}'`, {
          code: "ENOENT",
          errno: ERRNO.ENOENT,
          syscall: "stat",
          path: resolved,
        });
      }
      return new Stats(info);
    },
    readdirSync(dir, options) {
      const resolved = toPath(dir);
      let entries;
      try {
        entries = ops.op_nextrs_fs_readdir(resolved);
      } catch (error) {
        throw translateFsError(error, "scandir", resolved);
      }
      if (options?.withFileTypes) return entries.map(([name, isDir]) => new Dirent(name, resolved, isDir));
      return entries.map(([name]) => name);
    },
    realpathSync(file) {
      const resolved = toPath(file);
      try {
        return ops.op_nextrs_fs_realpath(resolved);
      } catch (error) {
        throw translateFsError(error, "realpath", resolved);
      }
    },
    accessSync(file, mode = 0) {
      const resolved = toPath(file);
      if (mode & 2) throw readOnly("access", resolved);
      if (fsSync.statSync(resolved, { throwIfNoEntry: true }) === undefined) return;
    },
  };
  fsSync.lstatSync = fsSync.statSync;
  fsSync.realpathSync.native = fsSync.realpathSync;

  const WRITE_OPERATIONS = [
    "writeFile", "appendFile", "mkdir", "mkdtemp", "rm", "rmdir", "unlink", "rename", "copyFile",
    "cp", "symlink", "link", "chmod", "chown", "utimes", "truncate", "open",
  ];

  const fs = { ...fsSync, constants: { F_OK: 0, R_OK: 4, W_OK: 2, X_OK: 1 } };
  for (const name of WRITE_OPERATIONS) {
    fs[`${name}Sync`] = (file) => {
      throw readOnly(name, String(file));
    };
    fs[name] = (file, ...rest) => {
      const callback = rest.findLast((arg) => typeof arg === "function");
      const error = readOnly(name, String(file));
      if (callback) process.nextTick(callback, error);
      else throw error;
    };
  }
  fs.createWriteStream = (file) => {
    throw readOnly("open", String(file));
  };
  fs.createReadStream = (file) => unsupported("node:fs", "createReadStream", String(file));
  fs.watch = () => unsupported("node:fs", "watch");
  fs.watchFile = () => unsupported("node:fs", "watchFile");

  // --- fs: writes to standard output and error --------------------------
  // fs.write/writeSync and fs.fsync/fsyncSync on file descriptors 1 and 2,
  // the process's standard output and error (where console and
  // process.stdout write too), as Node does them: pino's default
  // destination (sonic-boom) logs this way. They are the only descriptors
  // JavaScript can use: nothing can be opened for writing, so any other
  // number is EBADF, as Node reports for a descriptor that is not open.
  // The write itself is synchronous, as process.stdout's is here; fs.write
  // calls back on the next tick, fs.fsync once the disk answers.
  // Positional writes are not supported.
  function argTypeError(name, expected, value) {
    const received = value === null ? "null" : typeof value === "object" ? `an instance of ${value.constructor?.name ?? "Object"}` : `type ${typeof value} (${String(value)})`;
    return Object.assign(new TypeError(`The "${name}" argument must be ${expected}. Received ${received}`), { code: "ERR_INVALID_ARG_TYPE" });
  }
  function rangeError(name, range, value) {
    return Object.assign(new RangeError(`The value of "${name}" is out of range. It must be ${range}. Received ${value}`), { code: "ERR_OUT_OF_RANGE" });
  }
  function validatedFd(fd) {
    if (typeof fd !== "number") throw argTypeError("fd", "of type number", fd);
    if (!Number.isInteger(fd)) throw rangeError("fd", "an integer", fd);
    if (fd < 0 || fd > 2147483647) throw rangeError("fd", ">= 0 && <= 2147483647", fd);
    return fd;
  }
  const BUFFER_TYPES = "of type string or an instance of Buffer, TypedArray, or DataView";
  // Node's argument forms: (fd, buffer, offset, length, position),
  // (fd, buffer, { offset, length, position }), (fd, string, position,
  // encoding). Returns the bytes to write.
  function stdioBytes(buffer, offsetOrOptions, length, position) {
    if (ArrayBuffer.isView(buffer)) {
      let offset = offsetOrOptions;
      if (offset !== null && typeof offset === "object") {
        ({ offset = 0, length = buffer.byteLength - offset, position = null } = offset);
      }
      if (offset == null || typeof offset === "function") offset = 0;
      else if (typeof offset !== "number") throw argTypeError("offset", "of type number", offset);
      else if (!Number.isInteger(offset)) throw rangeError("offset", "an integer", offset);
      if (typeof length !== "number") length = buffer.byteLength - offset;
      if (offset < 0 || offset > buffer.byteLength) throw rangeError("offset", `>= 0 && <= ${buffer.byteLength}`, offset);
      if (!Number.isInteger(length) || length < 0 || length > buffer.byteLength - offset) {
        throw rangeError("length", `>= 0 && <= ${buffer.byteLength - offset}`, length);
      }
      if (typeof position === "number") unsupported("node:fs", "write", "positional writes to standard output and error");
      return new Uint8Array(buffer.buffer, buffer.byteOffset + offset, length);
    }
    if (typeof buffer !== "string") throw argTypeError("buffer", BUFFER_TYPES, buffer);
    // For a string the third argument is the position, the fourth the
    // encoding.
    if (typeof offsetOrOptions === "number") unsupported("node:fs", "write", "positional writes to standard output and error");
    return Buffer.from(buffer, typeof length === "string" ? length : "utf8");
  }
  // Op errors arrive as "CODE (errno): reason"; Node's message is
  // "CODE: reason, syscall".
  function stdioError(error, syscall) {
    const match = /^([A-Z0-9]+) \((-?\d+)\): (.*)$/.exec(String(error?.message ?? error));
    if (!match) return error;
    const [, code, errno, reason] = match;
    return nodeError(`${code}: ${reason}, ${syscall}`, { errno: Number(errno), code, syscall });
  }
  fs.writeSync = function writeSync(fd, buffer, offsetOrOptions, length, position) {
    fd = validatedFd(fd);
    const bytes = stdioBytes(buffer, offsetOrOptions, length, position);
    try {
      return ops.op_nextrs_stdio_write(fd, bytes);
    } catch (error) {
      throw stdioError(error, "write");
    }
  };
  fs.write = function write(fd, buffer, offsetOrOptions, length, position, callback) {
    fd = validatedFd(fd);
    // The callback is the last function argument (Node's maybeCallback).
    callback = [offsetOrOptions, length, position, callback].findLast((arg) => typeof arg === "function");
    if (typeof callback !== "function") throw argTypeError("cb", "of type function", callback);
    if (typeof position === "function") position = undefined;
    if (typeof length === "function") length = undefined;
    const bytes = stdioBytes(buffer, offsetOrOptions, length, position);
    let written = 0;
    let failure = null;
    try {
      written = ops.op_nextrs_stdio_write(fd, bytes);
    } catch (error) {
      failure = stdioError(error, "write");
    }
    process.nextTick(callback, failure, written, buffer);
  };
  fs.fsyncSync = function fsyncSync(fd) {
    fd = validatedFd(fd);
    try {
      ops.op_nextrs_stdio_fsync(fd);
    } catch (error) {
      throw stdioError(error, "fsync");
    }
  };
  // Off the isolate thread (src/stdio.rs): on a busy disk an fsync can
  // take seconds, and Node runs it on its threadpool.
  fs.fsync = function fsync(fd, callback) {
    fd = validatedFd(fd);
    if (typeof callback !== "function") throw argTypeError("cb", "of type function", callback);
    ops.op_nextrs_stdio_fsync_async(fd).then(
      () => callback(null),
      (error) => callback(stdioError(error, "fsync")),
    );
  };

  // Callback forms of the read operations.
  for (const name of ["readFile", "stat", "lstat", "readdir", "realpath", "access"]) {
    const sync = fsSync[`${name}Sync`];
    fs[name] = (...args) => {
      const callback = args.pop();
      if (typeof callback !== "function") throw new TypeError("The \"cb\" argument must be of type function");
      let result;
      let failure = null;
      try {
        result = sync(...args);
      } catch (error) {
        failure = error;
      }
      process.nextTick(() => (failure ? callback(failure) : callback(null, result)));
    };
  }
  fs.exists = (file, callback) => process.nextTick(callback, fsSync.existsSync(file));

  const fsPromises = { constants: fs.constants };
  for (const name of ["readFile", "stat", "lstat", "readdir", "realpath", "access"]) {
    const sync = fsSync[`${name}Sync`];
    fsPromises[name] = async (...args) => sync(...args);
  }
  for (const name of WRITE_OPERATIONS) {
    fsPromises[name] = async (file) => {
      throw readOnly(name, String(file));
    };
  }
  fs.promises = fsPromises;

  // --- crypto -----------------------------------------------------------
  const HASHES = { md5: 64, sha1: 64, sha256: 64, sha384: 128, sha512: 128 };

  function normalizeAlgorithm(algorithm) {
    const name = String(algorithm).toLowerCase().replace(/^rsa-/, "").replace("-", "");
    if (!(name in HASHES)) return unsupported("node:crypto", "createHash", `digest algorithm '${algorithm}'`);
    return name;
  }

  const toBytes = (data, encoding) =>
    typeof data === "string" ? Buffer.from(data, encoding || "utf8") : Buffer.from(data.buffer ?? data, data.byteOffset ?? 0, data.byteLength);

  const digestBytes = (algorithm, bytes) => Buffer.from(ops.op_nextrs_hash(algorithm, bytes));

  class Hash {
    #algorithm;
    #chunks = [];
    #done = false;

    constructor(algorithm) {
      this.#algorithm = normalizeAlgorithm(algorithm);
    }

    update(data, encoding) {
      if (this.#done) throw nodeError("Digest already called", { code: "ERR_CRYPTO_HASH_FINALIZED" });
      this.#chunks.push(toBytes(data, encoding));
      return this;
    }

    digest(encoding) {
      if (this.#done) throw nodeError("Digest already called", { code: "ERR_CRYPTO_HASH_FINALIZED" });
      this.#done = true;
      const out = digestBytes(this.#algorithm, Buffer.concat(this.#chunks));
      return encoding && encoding !== "buffer" ? out.toString(encoding) : out;
    }

    copy() {
      const copy = new Hash(this.#algorithm);
      for (const chunk of this.#chunks) copy.update(chunk);
      return copy;
    }
  }

  // RFC 2104 over the Rust digests.
  class Hmac {
    #algorithm;
    #key;
    #chunks = [];

    constructor(algorithm, key) {
      this.#algorithm = normalizeAlgorithm(algorithm);
      const blockSize = HASHES[this.#algorithm];
      let keyBytes = toBytes(typeof key === "string" ? key : key?.export?.() ?? key);
      if (keyBytes.length > blockSize) keyBytes = digestBytes(this.#algorithm, keyBytes);
      this.#key = Buffer.alloc(blockSize);
      keyBytes.copy(this.#key);
    }

    update(data, encoding) {
      this.#chunks.push(toBytes(data, encoding));
      return this;
    }

    digest(encoding) {
      const pad = (byte) => Buffer.from(this.#key.map((b) => b ^ byte));
      const inner = digestBytes(this.#algorithm, Buffer.concat([pad(0x36), ...this.#chunks]));
      const out = digestBytes(this.#algorithm, Buffer.concat([pad(0x5c), inner]));
      return encoding && encoding !== "buffer" ? out.toString(encoding) : out;
    }
  }

  // Web Crypto is 02_webcrypto.js; node:crypto re-exports it.
  const { webcrypto, subtle, getRandomValues, randomUUID } = internal.webcrypto;

  function randomBytes(size, callback) {
    const bytes = Buffer.alloc(size);
    ops.op_nextrs_random_fill(bytes);
    if (typeof callback === "function") {
      process.nextTick(callback, null, bytes);
      return undefined;
    }
    return bytes;
  }

  const crypto = {
    createHash: (algorithm) => new Hash(algorithm),
    createHmac: (algorithm, key) => new Hmac(algorithm, key),
    randomBytes,
    randomUUID,
    getRandomValues,
    randomFillSync(buffer, offset = 0, size) {
      const view = new Uint8Array(buffer.buffer ?? buffer, (buffer.byteOffset ?? 0) + offset, size ?? buffer.byteLength - offset);
      ops.op_nextrs_random_fill(view);
      return buffer;
    },
    randomInt(min, max, callback) {
      if (max === undefined || typeof max === "function") {
        callback = max;
        max = min;
        min = 0;
      }
      const range = max - min;
      if (!Number.isSafeInteger(range) || range <= 0 || range > 2 ** 48) throw new RangeError("Invalid randomInt range");
      const limit = 2 ** 48 - (2 ** 48 % range);
      let value;
      do {
        value = randomBytes(6).readUIntBE(0, 6);
      } while (value >= limit);
      const result = min + (value % range);
      if (typeof callback === "function") return process.nextTick(callback, null, result);
      return result;
    },
    timingSafeEqual(a, b) {
      if (a.byteLength !== b.byteLength) throw new RangeError("Input buffers must have the same byte length");
      const x = new Uint8Array(a.buffer ?? a, a.byteOffset ?? 0, a.byteLength);
      const y = new Uint8Array(b.buffer ?? b, b.byteOffset ?? 0, b.byteLength);
      let diff = 0;
      for (let i = 0; i < x.length; i++) diff |= x[i] ^ y[i];
      return diff === 0;
    },
    getHashes: () => Object.keys(HASHES),
    webcrypto,
    subtle,
    constants: {},
  };
  // HKDF (RFC 5869), as node:crypto's hkdf and hkdfSync: libraries pick
  // it over Web Crypto when it exists (Auth.js's @panva/hkdf does).
  const NODE_HKDF_HASHES = { sha1: "SHA-1", sha256: "SHA-256", sha384: "SHA-384", sha512: "SHA-512" };
  const HKDF_LENGTHS = { sha1: 20, sha256: 32, sha384: 48, sha512: 64 };
  function hkdfBytes(value, name) {
    if (typeof value === "string") return Buffer.from(value, "utf8");
    if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    if (value instanceof ArrayBuffer) return new Uint8Array(value);
    if (value && typeof value === "object" && value.type === "secret") return unsupported("node:crypto", "hkdf", "a KeyObject as the key");
    const error = new TypeError(`The "${name}" argument must be of type string or an instance of ArrayBuffer, Buffer, TypedArray or DataView.`);
    error.code = "ERR_INVALID_ARG_TYPE";
    throw error;
  }
  function hkdfSync(digest, ikm, salt, info, keylen) {
    const hash = String(digest).toLowerCase();
    if (!NODE_HKDF_HASHES[hash]) {
      const error = new TypeError(`Invalid digest: ${digest}`);
      error.code = "ERR_CRYPTO_INVALID_DIGEST";
      throw error;
    }
    const key = hkdfBytes(ikm, "ikm");
    const saltBytes = hkdfBytes(salt, "salt");
    const infoBytes = hkdfBytes(info, "info");
    if (infoBytes.byteLength > 1024) {
      const error = new RangeError('The value of "info" is out of range. It must be <= 1024.');
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    if (!Number.isInteger(keylen) || keylen < 0 || keylen > 255 * HKDF_LENGTHS[hash]) {
      const error = new RangeError(`The value of "keylen" is out of range.`);
      error.code = keylen > 255 * HKDF_LENGTHS[hash] ? "ERR_CRYPTO_INVALID_KEYLEN" : "ERR_OUT_OF_RANGE";
      throw error;
    }
    // Node (OpenSSL) refuses to derive nothing.
    if (keylen === 0) throw new Error("Deriving bits failed");
    const out = ops.op_nextrs_hkdf_bytes(NODE_HKDF_HASHES[hash], key, saltBytes, infoBytes, keylen);
    return out.buffer.slice(out.byteOffset, out.byteOffset + out.byteLength);
  }
  crypto.hkdfSync = hkdfSync;
  crypto.hkdf = function hkdf(digest, ikm, salt, info, keylen, callback) {
    if (typeof callback !== "function") {
      const error = new TypeError('The "callback" argument must be of type function');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    // Argument errors throw synchronously, as in Node; the result is async.
    const out = hkdfSync(digest, ikm, salt, info, keylen);
    process.nextTick(callback, null, out);
  };
  for (const name of ["createSign", "createVerify", "createECDH", "createDiffieHellman", "generateKeyPair", "generateKeyPairSync", "scrypt", "scryptSync", "publicEncrypt", "privateDecrypt", "sign", "verify"]) {
    crypto[name] = () => unsupported("node:crypto", name);
  }

  // KeyObject for secret keys (createSecretKey). jsonwebtoken, which Next
  // signs its Preview Mode cookie with, checks `instanceof KeyObject` and
  // turns a plain secret into one. Asymmetric KeyObjects are not
  // implemented: createPublicKey/createPrivateKey refuse key material
  // (PEM, DER objects, JWK) as unsupported, and fail like Node's decoder
  // for what is not a key at all (a plain secret string, which
  // jsonwebtoken tries first).
  const keyBytes = new WeakMap();
  class KeyObject {
    constructor(type, handle) {
      if (type !== "secret" || handle !== keyBytes) {
        const error = new TypeError('The "type" argument must be one of: \'secret\', \'public\', \'private\'.');
        error.code = "ERR_INVALID_ARG_VALUE";
        throw error;
      }
    }
    get type() {
      return "secret";
    }
    get symmetricKeySize() {
      return keyBytes.get(this).byteLength;
    }
    get asymmetricKeyType() {
      return undefined;
    }
    export(options) {
      const bytes = Buffer.from(keyBytes.get(this));
      if (options?.format === "jwk") return { kty: "oct", k: bytes.toString("base64url") };
      return bytes;
    }
    equals(other) {
      return other instanceof KeyObject && Buffer.compare(keyBytes.get(this), keyBytes.get(other)) === 0;
    }
  }
  function createSecretKey(key, encoding) {
    const bytes = typeof key === "string" ? Buffer.from(key, encoding || "utf8") : Buffer.from(hkdfBytes(key, "key"));
    const object = new KeyObject("secret", keyBytes);
    keyBytes.set(object, bytes);
    return object;
  }
  function asymmetricKey(name) {
    return function createAsymmetricKey(key) {
      const material = key && typeof key === "object" && !ArrayBuffer.isView(key) && !(key instanceof ArrayBuffer) ? key.key : key;
      const text = typeof material === "string" ? material : ArrayBuffer.isView(material) ? Buffer.from(material.buffer, material.byteOffset, material.byteLength).toString("latin1") : "";
      const isKeyMaterial = text.includes("-----BEGIN") || (key && typeof key === "object" && !ArrayBuffer.isView(key) && (key.format === "der" || key.format === "jwk" || key.kty)) || material instanceof KeyObject;
      if (isKeyMaterial) return unsupported("node:crypto", name, "asymmetric keys");
      const error = new Error("error:1E08010C:DECODER routines::unsupported");
      error.code = "ERR_OSSL_UNSUPPORTED";
      error.library = "DECODER routines";
      error.reason = "unsupported";
      throw error;
    };
  }
  crypto.KeyObject = KeyObject;
  crypto.createSecretKey = createSecretKey;
  crypto.createPublicKey = asymmetricKey("createPublicKey");
  crypto.createPrivateKey = asymmetricKey("createPrivateKey");

  // PBKDF2 (RFC 8018) in Rust: Next.js derives its Preview Mode key with
  // pbkdf2Sync(secret, salt, 100000, 32, "sha512").
  const PBKDF2_DIGESTS = new Set(["sha1", "sha256", "sha384", "sha512"]);
  const PBKDF2_DIGEST_BYTES = { sha1: 20, sha256: 32, sha384: 48, sha512: 64 };
  const PBKDF2_MAX_WORK = 2 ** 23;
  function pbkdf2Sync(password, salt, iterations, keylen, digest) {
    const name = String(digest).toLowerCase().replace("-", "");
    if (!PBKDF2_DIGESTS.has(name)) {
      const error = new TypeError(`Invalid digest: ${digest}`);
      error.code = "ERR_CRYPTO_INVALID_DIGEST";
      throw error;
    }
    if (!Number.isInteger(iterations) || iterations < 1 || iterations > 2 ** 31 - 1) {
      const error = new RangeError(`The value of "iterations" is out of range. It must be >= 1 && <= 2147483647. Received ${iterations}`);
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    if (!Number.isInteger(keylen) || keylen < 0 || keylen > 2 ** 31 - 1) {
      const error = new RangeError(`The value of "keylen" is out of range. It must be >= 0 && <= 2147483647. Received ${keylen}`);
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    // NextRS bounds one call's work (RC6-05): PBKDF2 runs on the request's
    // isolate, where it cannot be interrupted. The same check is in Rust.
    const blocks = Math.ceil(keylen / PBKDF2_DIGEST_BYTES[name]);
    if (iterations * blocks > PBKDF2_MAX_WORK) {
      const error = new RangeError(`PBKDF2 work (${iterations} iterations × ${blocks} output blocks) is above NextRS's limit of ${PBKDF2_MAX_WORK} per call`);
      error.code = "ERR_NEXTRS_CRYPTO_LIMIT";
      throw error;
    }
    const out = ops.op_nextrs_pbkdf2(name, hkdfBytes(password, "password"), hkdfBytes(salt, "salt"), iterations, keylen);
    return Buffer.from(out.buffer, out.byteOffset, out.byteLength);
  }
  crypto.pbkdf2Sync = pbkdf2Sync;
  crypto.pbkdf2 = function pbkdf2(password, salt, iterations, keylen, digest, callback) {
    if (typeof callback !== "function") {
      const error = new TypeError('The "callback" argument must be of type function');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    const out = pbkdf2Sync(password, salt, iterations, keylen, digest);
    process.nextTick(callback, null, out);
  };

  // createCipheriv/createDecipheriv for AES-GCM only (what Next.js's
  // Preview Mode encryption uses). The whole message is processed by
  // final(): update() returns an empty Buffer, so a caller that
  // concatenates update() and final() gets Node's bytes, and a decipher
  // never releases plaintext before its tag was checked. Other ciphers
  // throw NextRSUnsupportedError.
  const GCM_KEYS = { "aes-128-gcm": 16, "aes-192-gcm": 24, "aes-256-gcm": 32 };
  function cipherOutput(bytes, encoding) {
    return encoding && encoding !== "buffer" ? bytes.toString(encoding) : bytes;
  }
  class GcmCipher {
    #encrypt;
    #key;
    #iv;
    #chunks = [];
    #aad = Buffer.alloc(0);
    #tag = null;
    #done = false;

    constructor(encrypt, algorithm, key, iv, options) {
      const name = String(algorithm).toLowerCase();
      if (!(name in GCM_KEYS)) return unsupported("node:crypto", encrypt ? "createCipheriv" : "createDecipheriv", `cipher '${algorithm}' (NextRS implements AES-GCM only)`);
      if (options?.authTagLength !== undefined && options.authTagLength !== 16) return unsupported("node:crypto", "createCipheriv", "an AES-GCM tag other than 16 bytes");
      const keyBytes = Buffer.from(hkdfBytes(key?.type === "secret" ? key.export() : key, "key"));
      if (keyBytes.byteLength !== GCM_KEYS[name]) {
        const error = new RangeError("Invalid key length");
        error.code = "ERR_CRYPTO_INVALID_KEYLEN";
        throw error;
      }
      this.#encrypt = encrypt;
      this.#key = keyBytes;
      this.#iv = Buffer.from(hkdfBytes(iv, "iv"));
    }

    setAAD(buffer) {
      this.#aad = Buffer.from(hkdfBytes(buffer, "buffer"));
      return this;
    }

    setAutoPadding() {
      return this;
    }

    update(data, inputEncoding, outputEncoding) {
      if (this.#done) throw nodeError("Unsupported state", { code: "ERR_CRYPTO_INVALID_STATE" });
      this.#chunks.push(toBytes(data, inputEncoding));
      return cipherOutput(Buffer.alloc(0), outputEncoding);
    }

    final(outputEncoding) {
      if (this.#done) throw nodeError("Unsupported state", { code: "ERR_CRYPTO_INVALID_STATE" });
      this.#done = true;
      const data = Buffer.concat(this.#chunks);
      if (this.#encrypt) {
        const sealed = Buffer.from(ops.op_nextrs_node_aes_gcm(this.#key, true, this.#iv, this.#aad, data));
        this.#tag = sealed.subarray(sealed.length - 16);
        return cipherOutput(sealed.subarray(0, sealed.length - 16), outputEncoding);
      }
      if (!this.#tag) throw new Error("Unsupported state or unable to authenticate data");
      let plain;
      try {
        plain = ops.op_nextrs_node_aes_gcm(this.#key, false, this.#iv, this.#aad, Buffer.concat([data, this.#tag]));
      } catch {
        throw new Error("Unsupported state or unable to authenticate data");
      }
      return cipherOutput(Buffer.from(plain), outputEncoding);
    }

    getAuthTag() {
      if (!this.#encrypt || !this.#tag) throw nodeError("Invalid state for operation getAuthTag", { code: "ERR_CRYPTO_INVALID_STATE" });
      return Buffer.from(this.#tag);
    }

    setAuthTag(tag) {
      if (this.#encrypt || this.#done) throw nodeError("Invalid state for operation setAuthTag", { code: "ERR_CRYPTO_INVALID_STATE" });
      const bytes = Buffer.from(hkdfBytes(tag, "buffer"));
      if (bytes.byteLength !== 16) return unsupported("node:crypto", "setAuthTag", "an AES-GCM tag other than 16 bytes");
      this.#tag = bytes;
      return this;
    }
  }
  crypto.createCipheriv = (algorithm, key, iv, options) => new GcmCipher(true, algorithm, key, iv, options);
  crypto.createDecipheriv = (algorithm, key, iv, options) => new GcmCipher(false, algorithm, key, iv, options);

  // --- util -------------------------------------------------------------
  const kCustomPromisify = Symbol.for("nodejs.util.promisify.custom");

  function promisify(original) {
    if (typeof original !== "function") throw new TypeError('The "original" argument must be of type function');
    if (original[kCustomPromisify]) return original[kCustomPromisify];
    function fn(...args) {
      return new Promise((resolve, reject) => {
        original.call(this, ...args, (error, ...values) => {
          if (error) reject(error);
          else resolve(values.length > 1 ? values : values[0]);
        });
      });
    }
    Object.setPrototypeOf(fn, Object.getPrototypeOf(original));
    Object.defineProperty(fn, kCustomPromisify, { value: fn });
    return Object.defineProperties(fn, Object.getOwnPropertyDescriptors(original));
  }
  promisify.custom = kCustomPromisify;

  const types = {
    isPromise: core.isPromise,
    isRegExp: core.isRegExp,
    isDate: core.isDate,
    isNativeError: core.isNativeError,
    isAsyncFunction: core.isAsyncFunction,
    isGeneratorFunction: core.isGeneratorFunction,
    isGeneratorObject: core.isGeneratorObject,
    isMap: core.isMap,
    isSet: core.isSet,
    isWeakMap: core.isWeakMap,
    isWeakSet: core.isWeakSet,
    isMapIterator: core.isMapIterator,
    isSetIterator: core.isSetIterator,
    isProxy: core.isProxy,
    isArrayBuffer: core.isArrayBuffer,
    isAnyArrayBuffer: core.isAnyArrayBuffer,
    isSharedArrayBuffer: core.isSharedArrayBuffer,
    isArrayBufferView: core.isArrayBufferView,
    isTypedArray: core.isTypedArray,
    isDataView: core.isDataView,
    isBoxedPrimitive: core.isBoxedPrimitive,
    isModuleNamespaceObject: core.isModuleNamespaceObject,
    isUint8Array: (value) => value instanceof Uint8Array,
    isUint8ClampedArray: (value) => value instanceof Uint8ClampedArray,
    isUint16Array: (value) => value instanceof Uint16Array,
    isUint32Array: (value) => value instanceof Uint32Array,
    isInt8Array: (value) => value instanceof Int8Array,
    isInt16Array: (value) => value instanceof Int16Array,
    isInt32Array: (value) => value instanceof Int32Array,
    isFloat32Array: (value) => value instanceof Float32Array,
    isFloat64Array: (value) => value instanceof Float64Array,
    isBigInt64Array: (value) => value instanceof BigInt64Array,
    isBigUint64Array: (value) => value instanceof BigUint64Array,
  };

  const debugEnabled = new Set(String(boot.env.NODE_DEBUG ?? "").toUpperCase().split(/[\s,]+/).filter(Boolean));

  const util = {
    promisify,
    callbackify(original) {
      return function callbackified(...args) {
        const callback = args.pop();
        original.apply(this, args).then(
          (value) => process.nextTick(callback, null, value),
          (error) => process.nextTick(callback, error),
        );
      };
    },
    inherits(ctor, superCtor) {
      Object.defineProperty(ctor, "super_", { value: superCtor, writable: true, configurable: true });
      Object.setPrototypeOf(ctor.prototype, superCtor.prototype);
    },
    deprecate(fn, message, code) {
      let warned = false;
      return function deprecated(...args) {
        if (!warned) {
          warned = true;
          process.emitWarning(message, "DeprecationWarning", code);
        }
        return new.target ? Reflect.construct(fn, args, new.target) : fn.apply(this, args);
      };
    },
    // Logs only for sections listed in NODE_DEBUG, as in Node.
    debuglog(section) {
      const enabled = debugEnabled.has(String(section).toUpperCase());
      const log = enabled
        ? (...args) => core.print(`${String(section).toUpperCase()} ${process.pid}: ${internal.format(...args)}\n`, true)
        : () => {};
      log.enabled = enabled;
      return log;
    },
    inspect: internal.inspect,
    format: internal.format,
    types,
    isArray: Array.isArray,
    isDeepStrictEqual: () => unsupported("node:util", "isDeepStrictEqual"),
    TextEncoder,
    TextDecoder,
    stripVTControlCharacters: (text) => String(text).replace(/\u001b\[[0-9;]*[A-Za-z]/g, ""),
  };
  util.inspect.custom = Symbol.for("nodejs.util.inspect.custom");
  util.debug = util.debuglog;

  // --- events -----------------------------------------------------------
  const events = EventEmitter;
  events.setMaxListeners ??= function setMaxListeners(n, ...targets) {
    // EventTargets (AbortSignal) have no leak warning to configure here.
    for (const target of targets) if (target instanceof EventEmitter) target.setMaxListeners(n);
    if (targets.length === 0) EventEmitter.defaultMaxListeners = n;
  };
  events.addAbortListener ??= function addAbortListener(signal, listener) {
    if (signal.aborted) {
      queueMicrotask(() => listener());
    } else {
      signal.addEventListener("abort", listener, { once: true });
    }
    return { [Symbol.dispose]: () => signal.removeEventListener("abort", listener) };
  };
  events.getEventListeners ??= (target, name) =>
    target instanceof EventEmitter ? target.listeners(name) : unsupported("node:events", "getEventListeners", "EventTarget");

  // --- stream -----------------------------------------------------------
  // readable-stream's browser build declares these but lacks the adapters
  // they call. Same semantics as Node's lib/internal/webstreams/adapters.js.
  const { Readable, Writable } = stream;
  Readable.toWeb = function toWeb(readable, options = {}) {
    const objectMode = readable.readableObjectMode;
    return new ReadableStream(
      {
        start(controller) {
          readable.on("data", (chunk) => {
            controller.enqueue(!objectMode && Buffer.isBuffer(chunk) ? new Uint8Array(chunk) : chunk);
            if (controller.desiredSize <= 0) readable.pause();
          });
          readable.once("end", () => controller.close());
          readable.once("error", (error) => controller.error(error));
          readable.pause();
        },
        pull() {
          readable.resume();
        },
        cancel(reason) {
          readable.destroy(reason);
        },
      },
      options.strategy ?? (objectMode ? undefined : new CountQueuingStrategy({ highWaterMark: readable.readableHighWaterMark ?? 1 })),
    );
  };
  Readable.fromWeb = function fromWeb(readableStream, options = {}) {
    const reader = readableStream.getReader();
    let closed = false;
    return new Readable({
      objectMode: options.objectMode,
      highWaterMark: options.highWaterMark,
      encoding: options.encoding,
      signal: options.signal,
      read() {
        reader.read().then(
          ({ done, value }) => {
            if (done) {
              closed = true;
              this.push(null);
            } else {
              this.push(value);
            }
          },
          (error) => this.destroy(error),
        );
      },
      destroy(error, callback) {
        if (closed) return callback(error);
        reader.cancel(error).then(
          () => callback(error),
          (cancelError) => callback(cancelError),
        );
      },
    });
  };
  Writable.toWeb = () => unsupported("node:stream", "Writable.toWeb");
  Writable.fromWeb = () => unsupported("node:stream", "Writable.fromWeb");
  const streamWeb = {
    ReadableStream,
    ReadableStreamDefaultReader,
    ReadableStreamBYOBReader,
    ReadableByteStreamController,
    ReadableStreamDefaultController,
    WritableStream,
    WritableStreamDefaultWriter,
    TransformStream,
    ByteLengthQueuingStrategy,
    CountQueuingStrategy,
    TextEncoderStream,
    TextDecoderStream,
  };

  // --- timers -----------------------------------------------------------
  function abortError(signal) {
    return new DOMException(signal?.reason?.message ?? "The operation was aborted", "AbortError");
  }

  const timersPromises = {
    setTimeout(delay, value, options = {}) {
      return new Promise((resolve, reject) => {
        const signal = options.signal;
        if (signal?.aborted) return reject(abortError(signal));
        const timer = setTimeout(() => {
          signal?.removeEventListener("abort", onAbort);
          resolve(value);
        }, delay);
        if (options.ref === false) timer.unref();
        function onAbort() {
          clearTimeout(timer);
          reject(abortError(signal));
        }
        signal?.addEventListener("abort", onAbort, { once: true });
      });
    },
    setImmediate(value, options = {}) {
      return new Promise((resolve, reject) => {
        const signal = options.signal;
        if (signal?.aborted) return reject(abortError(signal));
        const immediate = setImmediate(() => {
          signal?.removeEventListener("abort", onAbort);
          resolve(value);
        });
        if (options.ref === false) immediate.unref();
        function onAbort() {
          clearImmediate(immediate);
          reject(abortError(signal));
        }
        signal?.addEventListener("abort", onAbort, { once: true });
      });
    },
    setInterval: () => unsupported("node:timers/promises", "setInterval"),
    scheduler: {
      wait: (delay, options) => timersPromises.setTimeout(delay, undefined, options),
      yield: () => timersPromises.setImmediate(),
    },
  };

  Object.defineProperty(setTimeout, kCustomPromisify, { value: timersPromises.setTimeout });
  Object.defineProperty(setImmediate, kCustomPromisify, { value: timersPromises.setImmediate });

  const timers = {
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    setImmediate,
    clearImmediate,
    promises: timersPromises,
  };

  // --- url --------------------------------------------------------------
  const nodeUrl = {
    URL,
    URLSearchParams,
    fileURLToPath(value) {
      const parsed = typeof value === "string" ? new URL(value) : value;
      if (parsed.protocol !== "file:") {
        throw nodeError("The URL must be of scheme file", { code: "ERR_INVALID_URL_SCHEME" });
      }
      return decodeURIComponent(parsed.pathname);
    },
    pathToFileURL(file) {
      const url = new URL("file://");
      let resolved = path.resolve(boot.projectDir, file);
      // path.resolve drops a trailing slash; Node keeps it.
      if (String(file).endsWith("/") && !resolved.endsWith("/")) resolved += "/";
      // Node's encodePathChars: the pathname setter leaves these as they are
      // ("%" would then read as an escape).
      url.pathname = resolved.replaceAll("%", "%25").replaceAll("\\", "%5C").replaceAll("\n", "%0A").replaceAll("\r", "%0D").replaceAll("\t", "%09");
      return url;
    },
    format(value) {
      if (value instanceof URL) return value.href;
      return unsupported("node:url", "format", "legacy URL objects");
    },
    parse: () => unsupported("node:url", "parse", "the legacy URL parser"),
    resolve: () => unsupported("node:url", "resolve", "the legacy URL parser"),
  };

  // --- async_hooks --------------------------------------------------------
  const asyncHooks = {
    AsyncLocalStorage: internal.AsyncLocalStorage,
    AsyncResource: internal.AsyncResource,
    createHook: () => unsupported("node:async_hooks", "createHook"),
    executionAsyncId: () => unsupported("node:async_hooks", "executionAsyncId"),
    triggerAsyncId: () => unsupported("node:async_hooks", "triggerAsyncId"),
    executionAsyncResource: () => unsupported("node:async_hooks", "executionAsyncResource"),
  };

  // --- vm ---------------------------------------------------------------
  const contexts = new WeakSet();
  // deno_core's host_defined_options_kind::VM_DYNAMIC_IMPORT_MISSING.
  const VM_DYNAMIC_IMPORT_MISSING = 1;
  function runInNewContext(code, sandbox = {}, options) {
    const filename = (typeof options === "string" ? options : options?.filename) ?? "evalmachine.<anonymous>";
    const [result, exception] = ops.op_nextrs_vm_run_in_new_context(String(code), filename, sandbox);
    if (exception !== undefined) throw exception;
    return result;
  }
  const vm = {
    runInNewContext,
    createContext(sandbox = {}) {
      contexts.add(sandbox);
      return sandbox;
    },
    runInContext(code, context, options) {
      if (!contexts.has(context)) throw new TypeError('The "contextifiedObject" argument must be an vm.Context');
      return runInNewContext(code, context, options);
    },
    isContext: (value) => contexts.has(value),
    compileFunction(code, params = [], options = {}) {
      // Tagged as node:vm code without an importModuleDynamically callback
      // (deno_core's VM_DYNAMIC_IMPORT_MISSING): import() inside it rejects
      // with ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING, as in Node, instead of
      // reaching the module loader.
      // Node's default name is not a path: as a file URL it would be a host.
      const name = options.filename ?? "evalmachine.<anonymous>";
      const specifier = name.startsWith("/") ? fileUrl(name) : `file:///${encodeURIComponent(name)}`;
      const [fn, error] = core.compileFunction(String(code), specifier, [VM_DYNAMIC_IMPORT_MISSING], params);
      if (error) throw error.thrown;
      return fn;
    },
    runInThisContext: () => unsupported("node:vm", "runInThisContext"),
    Script: class Script {
      constructor() {
        unsupported("node:vm", "Script");
      }
    },
  };

  // --- worker_threads / inspector: the facts of a main-thread runtime ----
  const workerThreads = {
    isMainThread: true,
    parentPort: null,
    workerData: null,
    threadId: 0,
    resourceLimits: {},
    MessageChannel,
    MessagePort,
    Worker: class Worker {
      constructor() {
        unsupported("node:worker_threads", "Worker");
      }
    },
    receiveMessageOnPort: () => unsupported("node:worker_threads", "receiveMessageOnPort"),
    // Cloning the object (structuredClone, postMessage), alone or inside
    // another value, then throws a DataCloneError, as in Node; undici marks
    // its Headers, Request and Response so. Without worker threads,
    // cloning is where the mark shows. The mark is deno_core's host-object
    // brand without a serializer, which V8's serializer refuses. Unlike
    // Node's private mark, it is a (non-enumerable) own symbol property,
    // objects inheriting from a marked object are refused too, and an
    // object that is not extensible cannot be marked. A prototype is not
    // marked: the mark would reach every object that inherits from it (in
    // Node it reaches none), up to Object.prototype for the whole isolate.
    markAsUncloneable(object) {
      if ((typeof object !== "object" && typeof object !== "function") || object === null) return;
      const isPrototype =
        object === Object.prototype ||
        object === Function.prototype ||
        (Object.hasOwn(object, "constructor") && object.constructor?.prototype === object);
      if (isPrototype) return;
      if (Object.isExtensible(object) && !Object.hasOwn(object, core.hostObjectBrand)) {
        Object.defineProperty(object, core.hostObjectBrand, { value: undefined, enumerable: false, configurable: false, writable: false });
      }
    },
  };
  const inspector = {
    // No inspector is active in this runtime.
    url: () => undefined,
    open: () => unsupported("node:inspector", "open"),
    close: () => unsupported("node:inspector", "close"),
    waitForDebugger: () => unsupported("node:inspector", "waitForDebugger"),
    Session: class Session {
      constructor() {
        unsupported("node:inspector", "Session");
      }
    },
    console,
  };

  // --- module (CommonJS loader) -------------------------------------------
  const decoder = new TextDecoder();
  // The URL CommonJS functions are compiled under: the referrer of their
  // import() (encoded as Node's pathToFileURL encodes, so `#`, `?` and `%`
  // in a path stay part of it).
  const fileUrl = (file) => nodeUrl.pathToFileURL(file).href;
  const stripBOM = (text) => (text.charCodeAt(0) === 0xfeff ? text.slice(1) : text);
  const readText = (file) => stripBOM(decoder.decode(readBytes(file)));

  // Resolution of require() is Node 22's, in the runtime's module resolver
  // (src/esm/resolve.rs, shared with import): op_nextrs_resolve_require
  // does package imports, self-reference and Module._findPath through the
  // read policy. Node's patchable entry points stay here.
  const isRelativeRequest = (request) =>
    request === "." || request === ".." || request.startsWith("./") || request.startsWith("../");

  // Resolutions by request, requiring directory, lookup paths and
  // registered extensions (the inputs of the answer; the build does not
  // change), as Node keeps Module._pathCache: a require() of a module
  // already loaded costs one map lookup, not a call into the resolver.
  const resolveCache = new Map();
  const RESOLVE_CACHE_LIMIT = 10_000;
  function resolveRequire(request, parentFile, paths, findOnly) {
    const extensions = Object.keys(Module._extensions);
    const key = `${findOnly ? 1 : 0}\0${request}\0${parentFile ? path.dirname(parentFile) : ""}\0${paths.join("\0")}\0${extensions.join("\0")}`;
    let resolved = resolveCache.get(key);
    if (resolved === undefined) {
      resolved = ops.op_nextrs_resolve_require(request, parentFile, paths, extensions, findOnly);
      if (resolveCache.size >= RESOLVE_CACHE_LIMIT) resolveCache.clear();
      // Misses are not cached: a module may be required before a file
      // the policy grants exists (never in a build; cheap either way).
      if (resolved !== "") resolveCache.set(key, resolved);
    }
    return resolved;
  }

  function nodeModulePaths(from) {
    const out = [];
    for (let dir = path.resolve(from); ; dir = path.dirname(dir)) {
      if (path.basename(dir) !== "node_modules") out.push(path.join(dir, "node_modules"));
      if (dir === "/") break;
    }
    return out;
  }

  const BUILTINS = new Map();
  const builtinCache = new Map();
  // Built-ins that exist only with the node: scheme (Node's
  // canBeRequiredWithoutScheme): require("test") is a package.
  const SCHEME_ONLY = new Set(["sea", "sqlite", "test", "test/reporters"]);
  const isBuiltin = (request) => {
    const id = String(request);
    return id.startsWith("node:") ? BUILTINS.has(id.slice(5)) : BUILTINS.has(id) && !SCHEME_ONLY.has(id);
  };

  function loadBuiltin(request) {
    const name = request.replace(/^node:/, "");
    trace(`require:${name}`);
    if (!builtinCache.has(name)) builtinCache.set(name, BUILTINS.get(name)());
    return builtinCache.get(name);
  }

  class Module {
    constructor(id = "", parent) {
      this.id = id;
      this.path = path.dirname(id);
      this.exports = {};
      this.filename = null;
      this.loaded = false;
      this.children = [];
      this.paths = [];
      this.parent = parent;
      if (parent?.children) parent.children.push(this);
    }

    require(id) {
      if (typeof id !== "string" || id === "") {
        throw nodeError(`The argument 'id' must be a non-empty string. Received ${String(id)}`, { code: "ERR_INVALID_ARG_VALUE" });
      }
      return Module._load(id, this, false);
    }

    load(filename) {
      this.filename = filename;
      this.paths = Module._nodeModulePaths(path.dirname(filename));
      // Node: the longest registered extension's loader, else .js's (which
      // loads .mjs as an ES module and .cjs as CommonJS, by format).
      Module._extensions[findLongestRegisteredExtension(filename)](this, filename);
      this.loaded = true;
    }

    _compile(content, filename, format) {
      const [fn, error] = core.compileFunction(content, fileUrl(filename), undefined, CJS_PARAMETERS);
      if (error) {
        // Node 22 (--experimental-detect-module, on by default): a .js file
        // without a package "type" whose syntax is a module's is an ES
        // module.
        if (format === "ambiguous" && isModuleSyntaxError(error.thrown)) {
          ops.op_nextrs_esm_mark_module(filename);
          return requireModule(this, filename);
        }
        throw error.thrown;
      }
      return fn.call(this.exports, this.exports, makeRequire(this), this, filename, path.dirname(filename));
    }

    static _resolveFilename(request, parent, _isMain, options) {
      if (isBuiltin(request)) return request;
      let paths;
      if (typeof options === "object" && options !== null && options.paths !== undefined) {
        if (!Array.isArray(options.paths)) {
          throw nodeError(`The property 'options.paths' is invalid. Received ${String(options.paths)}`, { code: "ERR_INVALID_ARG_VALUE" });
        }
        if (isRelativeRequest(request)) {
          paths = options.paths.map((base) => path.resolve(boot.projectDir, base));
        } else {
          const fakeParent = new Module("", null);
          paths = [];
          for (const base of options.paths) {
            fakeParent.paths = Module._nodeModulePaths(path.resolve(boot.projectDir, base));
            for (const lookup of Module._resolveLookupPaths(request, fakeParent)) {
              if (!paths.includes(lookup)) paths.push(lookup);
            }
          }
        }
      } else {
        paths = Module._resolveLookupPaths(request, parent) ?? [];
      }
      const resolved = resolveRequire(request, parent?.filename ?? "", paths, false);
      if (resolved !== "") return resolved;
      throw nodeError(`Cannot find module '${request}'\nRequire stack:\n- ${parent?.filename ?? boot.projectDir}`, {
        code: "MODULE_NOT_FOUND",
        requireStack: parent?.filename ? [parent.filename] : [],
      });
    }

    // Node's: the file `request` names on `paths` (exports of each
    // node_modules candidate, extensions, package main, index), or false.
    static _findPath(request, paths, _isMain) {
      if (!Array.isArray(paths)) return false;
      return resolveRequire(request, "", paths.map(String), true) || false;
    }

    // Node's: a relative request resolves from its parent's directory,
    // others from the parent's node_modules paths.
    static _resolveLookupPaths(request, parent) {
      if (isBuiltin(request)) return null;
      if (isRelativeRequest(request)) return [parent?.filename ? path.dirname(parent.filename) : boot.projectDir];
      return parent?.paths?.length ? [...parent.paths] : Module._nodeModulePaths(boot.projectDir);
    }

    static _load(request, parent, isMain) {
      if (request.startsWith("node:") && !isBuiltin(request)) {
        throw nodeError(`No such built-in module: ${request}`, { code: "ERR_UNKNOWN_BUILTIN_MODULE" });
      }
      const filename = Module._resolveFilename(request, parent, isMain);
      if (isBuiltin(filename)) return loadBuiltin(filename);
      const cached = Module._cache[filename];
      if (cached) {
        // Node's getExportsForCircularRequire: a require() back into an ES
        // module that is still being required cannot see its namespace.
        if (!cached.loaded && cached[kRequiringModule]) {
          throw nodeError(
            `Cannot require() ES Module ${filename} in a cycle. (from ${parent?.filename ?? boot.projectDir}) A cycle involving require(esm) is not allowed to maintain invariants mandated by the ECMAScript specification. Try making at least part of the dependency in the graph lazily loaded.`,
            { code: "ERR_REQUIRE_CYCLE_MODULE" },
          );
        }
        return cached.exports;
      }
      const module = new Module(filename, parent);
      Module._cache[filename] = module;
      try {
        module.load(filename);
      } catch (error) {
        delete Module._cache[filename];
        throw error;
      }
      return module.exports;
    }

    // Node's createRequire: an absolute path or a file URL (string or URL);
    // a directory path (trailing slash) resolves from inside it.
    static createRequire(filename) {
      let file;
      if (filename instanceof URL || (typeof filename === "string" && filename.startsWith("file:"))) {
        file = nodeUrl.fileURLToPath(filename);
      } else if (typeof filename === "string" && path.isAbsolute(filename)) {
        file = filename;
      } else {
        throw nodeError(`The argument 'filename' must be a file URL object, file URL string, or absolute path string. Received ${String(filename)}`, {
          code: "ERR_INVALID_ARG_VALUE",
        });
      }
      if (file.endsWith("/")) file = path.join(file, "noop.js");
      const module = new Module(file, null);
      module.filename = file;
      module.paths = Module._nodeModulePaths(path.dirname(file));
      return makeRequire(module);
    }

    static _nodeModulePaths(from) {
      return nodeModulePaths(from);
    }

    static isBuiltin(request) {
      return isBuiltin(request);
    }

    // Node answers undefined unless source maps are enabled, and this
    // runtime does not enable them.
    static findSourceMap() {
      return undefined;
    }
  }
  Module._cache = Object.create(null);
  Module._pathCache = Object.create(null);
  // Node 22.20's registered extensions (what require() probes).
  Module._extensions = Object.assign(Object.create(null), {
    ".js": (module, filename) => {
      // A .js file in a "type": "module" scope is an ES module (Node's
      // require(esm)); without a "type", _compile detects the syntax. .cjs
      // and other extensions without a loader are CommonJS.
      const format = ops.op_nextrs_esm_format(filename);
      if (format === "module") return requireModule(module, filename);
      return module._compile(readText(filename), filename, format === "ambiguous" ? format : "commonjs");
    },
    ".json": (module, filename) => {
      module.exports = JSON.parse(readText(filename));
    },
    ".node": (_module, filename) => unsupported("require", "native addon", filename),
  });

  // Node's findLongestRegisteredExtension: `.a.b` before `.b`, dotfiles
  // skipped, `.js` when none is registered.
  function findLongestRegisteredExtension(filename) {
    const name = path.basename(filename);
    let index;
    let start = 0;
    while ((index = name.indexOf(".", start)) !== -1) {
      start = index + 1;
      if (index === 0) continue;
      const extension = name.slice(index);
      if (Module._extensions[extension]) return extension;
    }
    return ".js";
  }
  Module.Module = Module;
  Module.wrap = (script) => `(function (exports, require, module, __filename, __dirname) { ${script}\n});`;

  // --- ES modules (esm/loader.rs) -------------------------------------
  const CJS_PARAMETERS = ["exports", "require", "module", "__filename", "__dirname"];

  // V8's messages for module syntax in a CommonJS function body, as Node
  // 22's detection matches them (src/node_contextify.cc).
  const MODULE_SYNTAX_MESSAGES = new Set([
    "Cannot use import statement outside a module",
    "Unexpected token 'export'",
    "Cannot use 'import.meta' outside a module",
  ]);
  // Errors only CommonJS's wrapper causes; with them Node retries the
  // source as a module (top-level await, or a top-level declaration of a
  // wrapper parameter).
  const CJS_ONLY_MESSAGES = new Set([
    "Identifier 'module' has already been declared",
    "Identifier 'exports' has already been declared",
    "Identifier 'require' has already been declared",
    "Identifier '__filename' has already been declared",
    "Identifier '__dirname' has already been declared",
    "await is only valid in async functions and the top level bodies of modules",
  ]);
  function isModuleSyntaxError(error) {
    const message = error instanceof SyntaxError ? error.message : null;
    return MODULE_SYNTAX_MESSAGES.has(message) || CJS_ONLY_MESSAGES.has(message);
  }

  // require() of an ES module (Node 22.12+): the module map's namespace,
  // evaluated synchronously; a graph with top-level await, or a cycle back
  // into a module being required, is refused with Node's codes.
  const kRequiringModule = Symbol("nextrs.requiringModule");
  // JavaScript can run while deno_core loads a module graph inside
  // op_import_sync's blocking executor: the module loader's hook (names,
  // detect; an application's patched Module._resolveFilename runs there)
  // and a user Error.prepareStackTrace formatting a load error. require(esm)
  // from there would nest that executor, which aborts the process; it is
  // refused instead (the hook's counter, and the executor itself).
  let resolving = 0;
  function requireModule(module, filename) {
    if (resolving > 0 || !ops.op_nextrs_esm_can_import_sync()) {
      throw nodeError(`require() of the ES module ${filename} while the module loader resolves an import is not supported by NextRS`, {
        code: "ERR_NEXTRS_UNSUPPORTED",
      });
    }
    let namespace;
    module[kRequiringModule] = true;
    try {
      namespace = ops.op_import_sync(nodeUrl.pathToFileURL(filename).href);
    } catch (thrown) {
      const error = evaluationError(thrown);
      const message = String(error?.message ?? "");
      const parent = module.parent?.filename ?? boot.projectDir;
      if (message.startsWith("Top-level await is not allowed in synchronous evaluation")) {
        throw nodeError(
          `require() cannot be used on an ESM graph with top-level await. Use import() instead.\n  From ${parent}\n  Requiring ${filename}`,
          { code: "ERR_REQUIRE_ASYNC_MODULE" },
        );
      }
      if (/^Cannot require\(\) ES Module .+ in a cycle\./.test(message)) {
        throw nodeError(
          `Cannot require() ES Module ${filename} in a cycle. (from ${parent}) A cycle involving require(esm) is not allowed to maintain invariants mandated by the ECMAScript specification. Try making at least part of the dependency in the graph lazily loaded.`,
          { code: "ERR_REQUIRE_CYCLE_MODULE" },
        );
      }
      throw error;
    }
    module.exports = namespace;
  }

  // deno_core's op_import_sync rethrows an exception the module graph
  // threw while it evaluated as a new error whose message is the original
  // `stack` (limitation L5 of the ESM design: the original object and its
  // own properties are lost). Restore the message and the stack's shape.
  function evaluationError(error) {
    if (!(error instanceof Error) || typeof error.message !== "string") return error;
    const prefix = `${error.name}: `;
    const frames = error.message.indexOf("\n    at ");
    if (!error.message.startsWith(prefix) || frames === -1) return error;
    const stack = error.message;
    const restored = new error.constructor(stack.slice(prefix.length, frames));
    Object.defineProperty(restored, "stack", { value: stack, writable: true, configurable: true });
    return restored;
  }

  let cjsParse = null;
  // The vendored cjs-module-lexer, compiled on first use.
  function lexer() {
    if (cjsParse === null) {
      const lexerModule = { exports: {} };
      const [fn, error] = core.compileFunction(ops.op_nextrs_esm_lexer_source(), "ext:nextrs/cjs-module-lexer.js", undefined, [
        "module",
        "exports",
      ]);
      if (error) throw error.thrown;
      fn(lexerModule, lexerModule.exports);
      cjsParse = lexerModule.exports.parse;
    }
    return cjsParse;
  }

  // Node's cjsPreparseModuleExports: the names the lexer finds in a
  // CommonJS file, with the names of the files it re-exports
  // (`module.exports = require(...)`, `__exportStar(require(...))`),
  // resolved as its require() resolves them. Cached; the set is recorded
  // before re-exports are followed, so cycles end.
  const cjsNames = new Map();
  const REEXPORT_DEPTH = 32;
  function commonJsExportNames(file, depth) {
    const cached = cjsNames.get(file);
    if (cached) return cached;
    const names = new Set();
    cjsNames.set(file, names);
    let found;
    try {
      found = lexer()(readText(file));
    } catch {
      found = { exports: [], reexports: [] };
    }
    for (const name of found.exports) names.add(name);
    if (depth < REEXPORT_DEPTH && found.reexports.length > 0) {
      const parent = new Module(file, null);
      parent.filename = file;
      parent.paths = Module._nodeModulePaths(path.dirname(file));
      for (const request of found.reexports) {
        let resolved;
        try {
          resolved = Module._resolveFilename(request, parent, false);
        } catch {
          continue;
        }
        const extension = path.extname(resolved);
        if ((extension === ".js" || extension === ".cjs" || !Module._extensions[extension]) && path.isAbsolute(resolved)) {
          for (const name of commonJsExportNames(resolved, depth + 1)) names.add(name);
        }
      }
    }
    return names;
  }

  // What the module loader's generated facades call. Frozen and not
  // replaceable; it grants nothing require() does not.
  const esmHook = Object.freeze({
    // node:<name>: the object require(name) returns, and the values of
    // Node's export names (a member NextRS lacks reads as require's
    // object reads it, without a diagnostic per member).
    builtin(name, names) {
      if (!BUILTINS.has(name)) throw nodeError(`No such built-in module: node:${name}`, { code: "ERR_UNKNOWN_BUILTIN_MODULE" });
      const exported = loadBuiltin(name);
      quietMembers = true;
      try {
        return [
          exported,
          names.map((key) => {
            try {
              return exported[key];
            } catch {
              return undefined;
            }
          }),
        ];
      } finally {
        quietMembers = false;
      }
    },
    // A CommonJS file (real path): module.exports from the require cache
    // (one instance for require and import), and the named exports' values
    // now, as Node snapshots them (own properties only; a throwing getter
    // reads as undefined).
    commonjs(file, names) {
      const exported = Module._load(file, null, false);
      const values = names.map((key) => {
        if (exported === null || exported === undefined || !Object.hasOwn(Object(exported), key)) return undefined;
        try {
          return exported[key];
        } catch {
          return undefined;
        }
      });
      return [exported, values];
    },
    // The named exports of a CommonJS file: well-formed strings only.
    names(file) {
      resolving++;
      try {
        return [...commonJsExportNames(file, 0)].filter((name) => typeof name === "string" && name !== "default" && name.isWellFormed());
      } finally {
        resolving--;
      }
    },
    // Whether a .js file without a package "type" has module syntax.
    detect(file) {
      resolving++;
      try {
        const [, error] = core.compileFunction(readText(file), fileUrl(file), undefined, CJS_PARAMETERS);
        return error !== undefined && error !== null && isModuleSyntaxError(error.thrown);
      } finally {
        resolving--;
      }
    },
  });
  Object.defineProperty(globalThis, Symbol.for("nextrs.esm"), {
    value: esmHook,
    writable: false,
    enumerable: false,
    configurable: false,
  });

  function makeRequire(module) {
    const require = (id) => module.require(id);
    require.resolve = (request, options) => Module._resolveFilename(request, module, false, options);
    require.resolve.paths = (request) => Module._resolveLookupPaths(request, module);
    require.cache = Module._cache;
    require.extensions = Module._extensions;
    require.main = undefined;
    return require;
  }

  // node:querystring, as Node's lib/querystring.js behaves (Next's API
  // body parser decodes urlencoded forms with it). parse: `+` is a space,
  // valid %XX escapes are decoded (an invalid one stays as written, and
  // bytes that are not UTF-8 become U+FFFD, as Node's unescapeBuffer
  // fallback does), repeated keys collect into arrays, at most maxKeys
  // pairs (1000; 0 means no limit), on an object without a prototype.
  const querystring = (() => {
    const hex = (c) => (c >= 48 && c <= 57 ? c - 48 : c >= 65 && c <= 70 ? c - 55 : c >= 97 && c <= 102 ? c - 87 : -1);
    const utf8 = new TextDecoder("utf-8");
    // Node's unescapeBuffer: char codes truncated to bytes, valid %XX
    // decoded, everything else kept as written.
    function unescapeBuffer(s, decodeSpaces) {
      s = String(s);
      const out = Buffer.alloc(s.length);
      let index = 0;
      let outIndex = 0;
      let hasHex = false;
      const maxLength = s.length - 2;
      while (index < s.length) {
        let current = s.charCodeAt(index);
        if (current === 43 && decodeSpaces) {
          out[outIndex++] = 32;
          index++;
          continue;
        }
        if (current === 37 && index < maxLength) {
          current = s.charCodeAt(++index);
          const high = hex(current);
          if (high < 0) {
            out[outIndex++] = 37;
            continue;
          }
          const low = hex(s.charCodeAt(++index));
          if (low < 0) {
            out[outIndex++] = 37;
            index--;
          } else {
            hasHex = true;
            current = high * 16 + low;
          }
        }
        out[outIndex++] = current & 0xff;
        index++;
      }
      return hasHex ? out.subarray(0, outIndex) : out;
    }
    function unescape(s, decodeSpaces) {
      try {
        return decodeURIComponent(s);
      } catch {
        return unescapeBuffer(s, decodeSpaces).toString();
      }
    }
    function escape(value) {
      if (typeof value !== "string") {
        if (typeof value === "object") value = String(value);
        else value += "";
      }
      return encodeURIComponent(value);
    }
    function primitive(v) {
      if (typeof v === "string") return v;
      if ((typeof v === "number" && isFinite(v)) || typeof v === "bigint") return "" + v;
      if (typeof v === "boolean") return v ? "true" : "false";
      return "";
    }
    function stringify(obj, sep = "&", eq = "=", options) {
      const encode = options && typeof options.encodeURIComponent === "function" ? options.encodeURIComponent : escape;
      if (obj === null || typeof obj !== "object") return "";
      const fields = [];
      for (const key of Object.keys(obj)) {
        const value = obj[key];
        const ks = encode(primitive(key)) + eq;
        if (Array.isArray(value)) {
          for (const item of value) fields.push(ks + encode(primitive(item)));
        } else {
          fields.push(ks + encode(primitive(value)));
        }
      }
      return fields.join(sep);
    }
    // Node's parse, ported line for line (lib/querystring.js): a piece is
    // decoded only when it holds a valid %XX escape, and the scan state
    // (`encodeCheck`) carries over from key to value as it does there.
    const isHex = (code) => hex(code) >= 0;
    const charCodes = (str) => Array.from({ length: str.length }, (_, i) => str.charCodeAt(i));
    function decodeStr(s, decoder) {
      try {
        return decoder(s);
      } catch {
        return unescape(s, true);
      }
    }
    function addKeyVal(obj, key, value, keyEncoded, valEncoded, decode) {
      if (key.length > 0 && keyEncoded) key = decodeStr(key, decode);
      if (value.length > 0 && valEncoded) value = decodeStr(value, decode);
      if (obj[key] === undefined) {
        obj[key] = value;
      } else {
        const current = obj[key];
        if (current.pop) current[current.length] = value;
        else obj[key] = [current, value];
      }
    }
    function parse(qs, sep, eq, options) {
      const obj = { __proto__: null };
      if (typeof qs !== "string" || qs.length === 0) return obj;
      const sepCodes = !sep ? [38] : charCodes(String(sep));
      const eqCodes = !eq ? [61] : charCodes(String(eq));
      const sepLen = sepCodes.length;
      const eqLen = eqCodes.length;
      let pairs = 1000;
      if (options && typeof options.maxKeys === "number") pairs = options.maxKeys > 0 ? options.maxKeys : -1;
      let decode = querystringUnescape;
      if (options && typeof options.decodeURIComponent === "function") decode = options.decodeURIComponent;
      const customDecode = decode !== querystringUnescape;
      let lastPos = 0;
      let sepIdx = 0;
      let eqIdx = 0;
      let key = "";
      let value = "";
      let keyEncoded = customDecode;
      let valEncoded = customDecode;
      const plusChar = customDecode ? "%20" : " ";
      let encodeCheck = 0;
      for (let i = 0; i < qs.length; ++i) {
        const code = qs.charCodeAt(i);
        if (code === sepCodes[sepIdx]) {
          if (++sepIdx === sepLen) {
            const end = i - sepIdx + 1;
            if (eqIdx < eqLen) {
              if (lastPos < end) {
                key += qs.slice(lastPos, end);
              } else if (key.length === 0) {
                if (--pairs === 0) return obj;
                lastPos = i + 1;
                sepIdx = eqIdx = 0;
                continue;
              }
            } else if (lastPos < end) {
              value += qs.slice(lastPos, end);
            }
            addKeyVal(obj, key, value, keyEncoded, valEncoded, decode);
            if (--pairs === 0) return obj;
            keyEncoded = valEncoded = customDecode;
            key = value = "";
            encodeCheck = 0;
            lastPos = i + 1;
            sepIdx = eqIdx = 0;
          }
        } else {
          sepIdx = 0;
          if (eqIdx < eqLen) {
            if (code === eqCodes[eqIdx]) {
              if (++eqIdx === eqLen) {
                const end = i - eqIdx + 1;
                if (lastPos < end) key += qs.slice(lastPos, end);
                encodeCheck = 0;
                lastPos = i + 1;
              }
              continue;
            } else {
              eqIdx = 0;
              if (!keyEncoded) {
                if (code === 37) {
                  encodeCheck = 1;
                  continue;
                } else if (encodeCheck > 0) {
                  if (isHex(code)) {
                    if (++encodeCheck === 3) keyEncoded = true;
                    continue;
                  } else {
                    encodeCheck = 0;
                  }
                }
              }
            }
            if (code === 43) {
              if (lastPos < i) key += qs.slice(lastPos, i);
              key += plusChar;
              lastPos = i + 1;
              continue;
            }
          }
          if (code === 43) {
            if (lastPos < i) value += qs.slice(lastPos, i);
            value += plusChar;
            lastPos = i + 1;
          } else if (!valEncoded) {
            if (code === 37) {
              encodeCheck = 1;
            } else if (encodeCheck > 0) {
              if (isHex(code)) {
                if (++encodeCheck === 3) valEncoded = true;
              } else {
                encodeCheck = 0;
              }
            }
          }
        }
      }
      if (lastPos < qs.length) {
        if (eqIdx < eqLen) key += qs.slice(lastPos);
        else if (sepIdx < sepLen) value += qs.slice(lastPos);
      } else if (eqIdx === 0 && key.length === 0) {
        return obj;
      }
      addKeyVal(obj, key, value, keyEncoded, valEncoded, decode);
      return obj;
    }
    // The default decoder, compared by identity as Node compares it.
    const querystringUnescape = (s, decodeSpaces) => unescape(s, decodeSpaces);
    return { parse, decode: parse, stringify, encode: stringify, escape, unescape: querystringUnescape, unescapeBuffer };
  })();

  // --- registry -----------------------------------------------------------
  // --- diagnostics_channel ---------------------------------------------
  // Node.js's lib/diagnostics_channel.js semantics (Node 22): named
  // channels with subscribers, store bindings run through
  // AsyncLocalStorage, and tracing channels. Channels are per isolate here
  // (per process in Node). A channel stays registered while it has
  // subscribers or bound stores; otherwise it is held weakly, as in Node,
  // so that dynamically named channels do not accumulate.
  const diagnosticsChannel = (() => {
    const invalidArg = (name, expected, value) =>
      Object.assign(new TypeError(`The "${name}" argument must be ${expected}. Received ${value === null ? "null" : typeof value}`), {
        code: "ERR_INVALID_ARG_TYPE",
      });
    const validateFunction = (value, name) => {
      if (typeof value !== "function") throw invalidArg(name, "of type function", value);
    };
    const registry = new Map(); // name -> WeakRef<Channel>
    const held = new Set(); // channels with subscribers or stores
    const cleanup = new FinalizationRegistry((name) => {
      if (registry.get(name)?.deref() === undefined) registry.delete(name);
    });
    const report = (error) => process.nextTick(() => {
      throw error;
    });

    class Channel {
      #subscribers = [];
      #stores = new Map();
      constructor(name) {
        this.name = name;
      }
      #update() {
        if (this.#subscribers.length > 0 || this.#stores.size > 0) held.add(this);
        else held.delete(this);
      }
      get hasSubscribers() {
        return this.#subscribers.length > 0 || this.#stores.size > 0;
      }
      subscribe(subscription) {
        validateFunction(subscription, "subscription");
        this.#subscribers = [...this.#subscribers, subscription];
        this.#update();
      }
      unsubscribe(subscription) {
        const index = this.#subscribers.indexOf(subscription);
        if (index === -1) return false;
        this.#subscribers = this.#subscribers.toSpliced(index, 1);
        this.#update();
        return true;
      }
      bindStore(store, transform) {
        this.#stores.set(store, transform);
        this.#update();
      }
      unbindStore(store) {
        if (!this.#stores.delete(store)) return false;
        this.#update();
        return true;
      }
      publish(data) {
        for (const onMessage of this.#subscribers) {
          try {
            onMessage(data, this.name);
          } catch (error) {
            report(error);
          }
        }
      }
      runStores(data, fn, thisArg, ...args) {
        let run = () => {
          this.publish(data);
          return Reflect.apply(fn, thisArg, args);
        };
        for (const [store, transform] of this.#stores) {
          const next = run;
          run = () => {
            let context;
            try {
              context = transform ? transform(data) : data;
            } catch (error) {
              report(error);
              return next();
            }
            return store.run(context, next);
          };
        }
        return run();
      }
    }

    function channel(name) {
      if (typeof name !== "string" && typeof name !== "symbol") throw invalidArg("channel", "of type string or symbol", name);
      const existing = registry.get(name)?.deref();
      if (existing) return existing;
      const created = new Channel(name);
      registry.set(name, new WeakRef(created));
      cleanup.register(created, name);
      return created;
    }

    const TRACE_EVENTS = ["start", "end", "asyncStart", "asyncEnd", "error"];
    class TracingChannel {
      constructor(nameOrChannels) {
        if (typeof nameOrChannels === "string") {
          for (const event of TRACE_EVENTS) this[event] = channel(`tracing:${nameOrChannels}:${event}`);
        } else if (nameOrChannels !== null && typeof nameOrChannels === "object") {
          for (const event of TRACE_EVENTS) {
            const value = nameOrChannels[event];
            if (!(value instanceof Channel)) throw invalidArg(`nameOrChannels.${event}`, "an instance of Channel", value);
            this[event] = value;
          }
        } else {
          throw invalidArg("nameOrChannels", "of type string or an instance of TracingChannel or Object", nameOrChannels);
        }
      }
      get hasSubscribers() {
        return TRACE_EVENTS.some((event) => this[event].hasSubscribers);
      }
      subscribe(handlers) {
        for (const event of TRACE_EVENTS) if (handlers[event]) this[event].subscribe(handlers[event]);
      }
      unsubscribe(handlers) {
        let done = true;
        for (const event of TRACE_EVENTS) {
          if (handlers[event] && !this[event].unsubscribe(handlers[event])) done = false;
        }
        return done;
      }
      traceSync(fn, context = {}, thisArg, ...args) {
        if (!this.hasSubscribers) return Reflect.apply(fn, thisArg, args);
        const { start, end, error } = this;
        return start.runStores(context, () => {
          try {
            const result = Reflect.apply(fn, thisArg, args);
            context.result = result;
            return result;
          } catch (err) {
            context.error = err;
            error.publish(context);
            throw err;
          } finally {
            end.publish(context);
          }
        });
      }
      tracePromise(fn, context = {}, thisArg, ...args) {
        if (!this.hasSubscribers) return Reflect.apply(fn, thisArg, args);
        const { start, end, asyncStart, asyncEnd, error } = this;
        function resolve(result) {
          context.result = result;
          asyncStart.publish(context);
          asyncEnd.publish(context);
          return result;
        }
        function reject(err) {
          context.error = err;
          error.publish(context);
          asyncStart.publish(context);
          asyncEnd.publish(context);
          return Promise.reject(err);
        }
        return start.runStores(context, () => {
          try {
            let promise = Reflect.apply(fn, thisArg, args);
            if (!(promise instanceof Promise)) promise = Promise.resolve(promise);
            return promise.then(resolve, reject);
          } catch (err) {
            context.error = err;
            error.publish(context);
            throw err;
          } finally {
            end.publish(context);
          }
        });
      }
      traceCallback(fn, position = -1, context = {}, thisArg, ...args) {
        if (!this.hasSubscribers) return Reflect.apply(fn, thisArg, args);
        const { start, end, asyncStart, asyncEnd, error } = this;
        const callback = args.at(position);
        validateFunction(callback, "callback");
        function wrappedCallback(err, res) {
          if (err) {
            context.error = err;
            error.publish(context);
          } else {
            context.result = res;
          }
          return asyncStart.runStores(context, () => {
            try {
              return Reflect.apply(callback, this, arguments);
            } finally {
              asyncEnd.publish(context);
            }
          });
        }
        args.splice(position, 1, wrappedCallback);
        return start.runStores(context, () => {
          try {
            return Reflect.apply(fn, thisArg, args);
          } catch (err) {
            context.error = err;
            error.publish(context);
            throw err;
          } finally {
            end.publish(context);
          }
        });
      }
    }

    return {
      channel,
      hasSubscribers: (name) => registry.get(name)?.deref()?.hasSubscribers ?? false,
      subscribe(name, subscription) {
        channel(name).subscribe(subscription);
      },
      unsubscribe(name, subscription) {
        const existing = registry.get(name)?.deref();
        return existing ? existing.unsubscribe(subscription) : false;
      },
      tracingChannel: (nameOrChannels) => new TracingChannel(nameOrChannels),
      Channel,
    };
  })();

  const implemented = {
    async_hooks: () => strict("async_hooks", asyncHooks),
    buffer: () =>
      // An ordinary object, as Node's: libraries call buffer.hasOwnProperty
      // (safer-buffer, inside the iconv-lite Next's body parser bundles).
      strict(
        "buffer",
        Object.assign({}, vendor.buffer, {
          Buffer,
          atob,
          btoa,
          Blob,
          File,
          isUtf8,
          isAscii,
          // This runtime's limits: the vendored Buffer's kMaxLength, and
          // V8's longest string on 64-bit platforms.
          constants: Object.freeze({ MAX_LENGTH: vendor.buffer.kMaxLength, MAX_STRING_LENGTH: (1 << 29) - 24 }),
        }),
      ),
    // Node's values for this platform (the deprecated union of os, fs and
    // crypto constants), from the generated shapes.
    constants: () => strict("constants", shapedObject("constants", shapeOf("constants"))),
    crypto: () => strict("crypto", crypto),
    diagnostics_channel: () => strict("diagnostics_channel", diagnosticsChannel),
    events: () => observed("events", events),
    fs: () => strict("fs", fs),
    "fs/promises": () => strict("fs/promises", fsPromises),
    inspector: () => strict("inspector", inspector),
    module: () => observed("module", Module),
    path: () => observed("path", path),
    "path/posix": () => observed("path/posix", path),
    querystring: () => strict("querystring", querystring),
    perf_hooks: () =>
      strict("perf_hooks", { performance, PerformanceEntry, PerformanceMark, PerformanceMeasure, monitorEventLoopDelay, createHistogram }),
    process: () => process,
    stream: () => observed("stream", stream),
    "stream/promises": () => observed("stream/promises", stream.promises),
    "stream/web": () => strict("stream/web", streamWeb),
    string_decoder: () => observed("string_decoder", vendor.string_decoder),
    timers: () => strict("timers", timers),
    "timers/promises": () => strict("timers/promises", timersPromises),
    url: () => strict("url", nodeUrl),
    util: () => strict("util", util),
    "util/types": () => strict("util/types", types),
    vm: () => strict("vm", vm),
    worker_threads: () => strict("worker_threads", workerThreads),
  };
  for (const [name, factory] of Object.entries(implemented)) BUILTINS.set(name, factory);
  // node:net, node:tls, node:dns and node:assert are registered by the
  // bootstrap scripts that follow (02_net.js, 02_tls.js, 02_dns.js,
  // 02_assert.js).
  for (const name of [
    "child_process", "cluster", "dgram",
    "domain", "http", "http2", "https", "punycode", "readline", "readline/promises",
    "repl", "sqlite", "test", "trace_events", "v8", "wasi",
  ]) {
    BUILTINS.set(name, () => unsupportedModule(name));
  }
  // node:os: the runtime's own description (as process reports it), the
  // host facts Node reads the same way (hostname, kernel release, home
  // directory, CPUs: from the host, not the container's CPU quota), and
  // Node's constants for this platform. Returning a path grants no access
  // to it. Other host details (memory, network interfaces, user, load,
  // uptime, temp directory) are not implemented: calling them throws
  // NextRSUnsupportedError.
  const os = {
    EOL: "\n",
    platform: () => process.platform,
    arch: () => process.arch,
    type: () => (process.platform === "linux" ? "Linux" : process.platform === "darwin" ? "Darwin" : "Windows_NT"),
    endianness: () => "LE",
    hostname: () => ops.op_nextrs_os_hostname(),
    release: () => ops.op_nextrs_os_release(),
    homedir: () => ops.op_nextrs_os_homedir(),
    cpus: () => ops.op_nextrs_os_cpus(),
    get constants() {
      const value = structuredClone(shapeOf("os").constants.value);
      Object.defineProperty(os, "constants", { value, enumerable: true });
      return value;
    },
  };
  // A module NextRS implements in part: `object`'s members; the members
  // Node has and NextRS lacks follow Node's shape (see unsupportedModule),
  // `absent` ones read as undefined (with a diagnostic) for libraries that
  // probe for them; other names read as undefined, as in Node.
  function partialModule(name, object, absent = new Set()) {
    const shape = shapeOf(name) ?? {};
    const missing = shapedObject(name, Object.fromEntries(Object.entries(shape).filter(([key]) => !(key in object) && !absent.has(key))));
    return new Proxy(object, {
      get(target, key, receiver) {
        if (typeof key === "symbol" || key in target) return Reflect.get(target, key, receiver);
        if (absent.has(key)) {
          const member = `node:${name}.${key}`;
          if (!quietMembers && !reported.has(member)) {
            reported.add(member);
            ops.op_nextrs_diagnostic("missing-member", `${member} is not implemented (read as undefined)`);
          }
          return undefined;
        }
        return missing[key];
      },
      has(target, key) {
        return key in target || key in missing;
      },
      ownKeys(target) {
        return [...new Set([...Reflect.ownKeys(target), ...Reflect.ownKeys(missing)])];
      },
      getOwnPropertyDescriptor(target, key) {
        return Reflect.getOwnPropertyDescriptor(target, key) ?? Reflect.getOwnPropertyDescriptor(missing, key);
      },
    });
  }
  // node:perf_hooks histograms. Node keeps an HdrHistogram; this keeps the
  // recorded values themselves (bounded: the oldest are overwritten past
  // HISTOGRAM_SAMPLES, which an event-loop monitor at 10 ms reaches after
  // about 17 minutes without a reset), and answers the same accessors.
  const HISTOGRAM_SAMPLES = 100_000;
  class RecordableHistogram {
    #values = [];
    #next = 0;
    #count = 0;
    #exceeds = 0;
    #min = Infinity;
    #max = 0;
    #sum = 0;
    #sumSquares = 0;
    #sorted = null;

    record(value) {
      const n = typeof value === "bigint" ? Number(value) : value;
      if (!Number.isFinite(n) || n < 1) {
        throw nodeError(`The value of "val" is out of range. It must be >= 1 && <= ${Number.MAX_SAFE_INTEGER}. Received ${value}`, { code: "ERR_OUT_OF_RANGE", name: "RangeError" });
      }
      if (this.#values.length < HISTOGRAM_SAMPLES) this.#values.push(n);
      else {
        this.#values[this.#next] = n;
        this.#next = (this.#next + 1) % HISTOGRAM_SAMPLES;
        this.#exceeds++;
      }
      this.#count++;
      this.#min = Math.min(this.#min, n);
      this.#max = Math.max(this.#max, n);
      this.#sum += n;
      this.#sumSquares += n * n;
      this.#sorted = null;
    }

    recordDelta() {
      const now = performance.now();
      if (this.lastDelta !== undefined) this.record(Math.max(1, Math.round((now - this.lastDelta) * 1e6)));
      this.lastDelta = now;
    }

    reset() {
      this.#values = [];
      this.#next = 0;
      this.#count = 0;
      this.#exceeds = 0;
      this.#min = Infinity;
      this.#max = 0;
      this.#sum = 0;
      this.#sumSquares = 0;
      this.#sorted = null;
    }

    // Node reports min as 9223372036854776000 and mean/stddev as NaN when empty.
    get count() { return this.#count; }
    get countBigInt() { return BigInt(this.#count); }
    get exceeds() { return this.#exceeds; }
    get exceedsBigInt() { return BigInt(this.#exceeds); }
    get min() { return this.#count ? this.#min : 9223372036854776000; }
    get minBigInt() { return this.#count ? BigInt(this.#min) : 9223372036854775807n; }
    get max() { return this.#max; }
    get maxBigInt() { return BigInt(this.#max); }
    get mean() { return this.#count ? this.#sum / this.#count : NaN; }
    get stddev() {
      if (!this.#count) return NaN;
      const mean = this.#sum / this.#count;
      return Math.sqrt(Math.max(0, this.#sumSquares / this.#count - mean * mean));
    }

    percentile(percentile) {
      if (typeof percentile !== "number" || !(percentile > 0 && percentile <= 100)) {
        throw nodeError(`The value of "percentile" is out of range. It must be > 0 && <= 100. Received ${percentile}`, { code: "ERR_OUT_OF_RANGE", name: "RangeError" });
      }
      if (!this.#values.length) return 0;
      this.#sorted ??= [...this.#values].sort((a, b) => a - b);
      const index = Math.min(this.#sorted.length - 1, Math.max(0, Math.ceil((percentile / 100) * this.#sorted.length) - 1));
      return this.#sorted[index];
    }

    percentileBigInt(percentile) {
      return BigInt(this.percentile(percentile));
    }

    get percentiles() {
      const out = new Map();
      if (!this.#values.length) return out.set(100, 0);
      for (const p of [0.001, 50, 75, 87.5, 93.75, 96.875, 98.4375, 99.21875, 100]) out.set(p, this.percentile(p));
      return out;
    }

    get percentilesBigInt() {
      return new Map([...this.percentiles].map(([k, v]) => [k, BigInt(v)]));
    }

    toJSON() {
      return { count: this.count, min: this.min, max: this.max, mean: this.mean, exceeds: this.exceeds, stddev: this.stddev, percentiles: Object.fromEntries(this.percentiles) };
    }
  }

  function createHistogram() {
    return new RecordableHistogram();
  }

  // As Node's ELDHistogram: an unref'd timer every `resolution` ms records
  // the time since the previous tick, in nanoseconds (so an idle loop
  // reports about `resolution` ms; a blocked one, more).
  class IntervalHistogram extends RecordableHistogram {
    #resolution;
    #timer = null;
    #last = 0;

    constructor(resolution) {
      super();
      this.#resolution = resolution;
    }

    enable() {
      if (this.#timer) return false;
      this.#last = performance.now();
      this.#timer = setInterval(() => {
        const now = performance.now();
        this.record(Math.max(1, Math.round((now - this.#last) * 1e6)));
        this.#last = now;
      }, this.#resolution);
      this.#timer.unref();
      return true;
    }

    disable() {
      if (!this.#timer) return false;
      clearInterval(this.#timer);
      this.#timer = null;
      return true;
    }

    [Symbol.dispose]() {
      this.disable();
    }
  }

  function monitorEventLoopDelay(options = {}) {
    const resolution = options?.resolution ?? 10;
    if (!Number.isInteger(resolution) || resolution < 1) {
      throw nodeError(`The value of "options.resolution" is out of range. It must be >= 1 && <= 2147483647. Received ${resolution}`, { code: "ERR_OUT_OF_RANGE", name: "RangeError" });
    }
    return new IntervalHistogram(resolution);
  }

  // node:zlib: the one-shot codecs (sync, and callback forms finishing on a
  // later turn as Node's do), over flate2. Next.js inflates the Partial
  // Prerendering resume data cache with inflateSync. Streams (createGzip,
  // ...), brotli, dictionaries and zstd stay unsupported.
  const zlibConstants = Object.freeze({
    Z_NO_FLUSH: 0, Z_PARTIAL_FLUSH: 1, Z_SYNC_FLUSH: 2, Z_FULL_FLUSH: 3, Z_FINISH: 4, Z_BLOCK: 5,
    Z_OK: 0, Z_STREAM_END: 1, Z_NEED_DICT: 2, Z_ERRNO: -1, Z_STREAM_ERROR: -2, Z_DATA_ERROR: -3,
    Z_MEM_ERROR: -4, Z_BUF_ERROR: -5, Z_VERSION_ERROR: -6, Z_NO_COMPRESSION: 0, Z_BEST_SPEED: 1,
    Z_BEST_COMPRESSION: 9, Z_DEFAULT_COMPRESSION: -1, Z_FILTERED: 1, Z_HUFFMAN_ONLY: 2, Z_RLE: 3,
    Z_FIXED: 4, Z_DEFAULT_STRATEGY: 0, DEFLATE: 1, INFLATE: 2, GZIP: 3, GUNZIP: 4, DEFLATERAW: 5,
    INFLATERAW: 6, UNZIP: 7,
  });
  // Node's default maxOutputLength is buffer.kMaxLength; NextRS bounds it.
  const ZLIB_MAX_OUTPUT = 1024 * 1024 * 1024;
  function zlibInput(data) {
    if (typeof data === "string") return Buffer.from(data);
    if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    if (data instanceof ArrayBuffer) return new Uint8Array(data);
    throw nodeError(`The "buffer" argument must be of type string or an instance of Buffer, TypedArray, DataView, or ArrayBuffer. Received ${typeof data}`, { code: "ERR_INVALID_ARG_TYPE", name: "TypeError" });
  }
  function zlibSync(mode) {
    return function (data, options = {}) {
      for (const key of ["dictionary", "info"]) {
        if (options?.[key]) unsupported(`zlib.${mode}Sync`, `option ${key}`);
      }
      const input = zlibInput(data);
      const max = options?.maxOutputLength ?? ZLIB_MAX_OUTPUT;
      try {
        return Buffer.from(ops.op_nextrs_zlib(mode, input, options?.level ?? -1, Math.min(max, ZLIB_MAX_OUTPUT)));
      } catch (error) {
        const message = String(error?.message ?? error);
        if (message.startsWith("ERR_BUFFER_TOO_LARGE")) {
          throw nodeError("Cannot create a Buffer larger than maxOutputLength", { code: "ERR_BUFFER_TOO_LARGE", name: "RangeError" });
        }
        if (message.startsWith("ERR_ZLIB: ")) {
          throw nodeError(message.slice("ERR_ZLIB: ".length), { code: "Z_DATA_ERROR", errno: -3 });
        }
        throw error;
      }
    };
  }
  const zlib = { constants: zlibConstants, codes: Object.freeze({ Z_OK: 0, Z_STREAM_END: 1, Z_NEED_DICT: 2, Z_ERRNO: -1, Z_STREAM_ERROR: -2, Z_DATA_ERROR: -3, Z_MEM_ERROR: -4, Z_BUF_ERROR: -5, Z_VERSION_ERROR: -6 }) };
  for (const mode of ["deflate", "inflate", "deflateRaw", "inflateRaw", "gzip", "gunzip", "unzip"]) {
    const sync = zlibSync(mode);
    zlib[`${mode}Sync`] = sync;
    zlib[mode] = function (data, options, callback) {
      if (typeof options === "function") [callback, options] = [options, {}];
      if (typeof callback !== "function") {
        throw nodeError(`The "callback" argument must be of type function. Received ${typeof callback}`, { code: "ERR_INVALID_ARG_TYPE", name: "TypeError" });
      }
      let result;
      let failure = null;
      try {
        result = sync(data, options);
      } catch (error) {
        failure = error;
      }
      setImmediate(() => (failure ? callback(failure) : callback(null, result)));
    };
  }
  BUILTINS.set("zlib", () => partialModule("zlib", zlib));
  BUILTINS.set("os", () => partialModule("os", os));
  // The global console (Node's module is that object); members it lacks
  // (Console) follow Node's shape.
  BUILTINS.set("console", () => partialModule("console", globalThis.console));
  // Node's deprecated alias of util.
  BUILTINS.set("sys", () => loadBuiltin("util"));
  // node:tty: no stream of the runtime is a terminal (process.stdout and
  // stderr say isTTY: false); logging libraries ask before using colors.
  BUILTINS.set("tty", () => partialModule("tty", { isatty: () => false }));
  // Later bootstrap scripts (02_net.js) register their modules here. A
  // lazily compiled script replaces its placeholder (below): the name is
  // already listed, and builtinModules keeps its identity.
  internal.registerBuiltin = (name, factory) => {
    const known = BUILTINS.has(name);
    BUILTINS.set(name, factory);
    if (!known) Module.builtinModules = [...BUILTINS.keys()].sort();
  };

  // Optional built-ins: their scripts (worker.rs LAZY_SCRIPTS) are compiled
  // in an isolate on the first load of one of their modules, not at every
  // bootstrap. Loading goes through loadBuiltin's cache as before, so
  // require(), import and the node: facades see one module object. Each
  // script runs once, in the async context of the bootstrap: 02_net.js
  // captures that (empty) frame for its socket pumps, which must never
  // hold the store of the request that happened to load it first.
  //
  // These scripts run after user code, which may have patched any global or
  // prototype by then, and they receive the runtime internals. So nothing on
  // the path that hands the internals over may be user-replaceable: the
  // context switch and the call are direct (no Function.prototype.apply),
  // the compile result is read by index (no array iterator), the run state
  // is a null-prototype record (no Set.prototype), and the constructors the
  // scripts use while they are evaluated are the bootstrap's, passed in as
  // parameters that shadow the globals of the same name. `internal` itself
  // has a null prototype (00_globals.js).
  const getAsyncContext = core.getAsyncContext;
  const setAsyncContext = core.setAsyncContext;
  const bootstrapFrame = getAsyncContext();
  // The root runner 02_net.js gives its socket pumps: the bootstrap's frame.
  const inRootContext = internal.AsyncLocalStorage.snapshot();
  const LAZY_PARAMS = ["nextrsInternal", "nextrsRootContext", "Object", "Symbol", "Set", "RegExp", "Error", "FinalizationRegistry"];
  const BootstrapObject = Object;
  const BootstrapSymbol = Symbol;
  const BootstrapSet = Set;
  const BootstrapRegExp = RegExp;
  const BootstrapError = Error;
  const BootstrapFinalizationRegistry = FinalizationRegistry;
  // file -> true once evaluated, or the error its evaluation threw: a script
  // runs at most once per isolate, and a failed one keeps failing the same
  // way instead of being re-run over its partial registrations.
  const lazyScripts = { __proto__: null };
  function runLazyScript(file) {
    const state = lazyScripts[file];
    if (state === true) return;
    if (state !== undefined) throw state;
    const compiled = core.compileFunction(ops.op_nextrs_lazy_script_source(file), `ext:nextrs/${file}`, undefined, LAZY_PARAMS);
    const fn = compiled[0];
    const error = compiled[1];
    if (error) throw error.thrown;
    const previous = getAsyncContext();
    setAsyncContext(bootstrapFrame);
    try {
      fn(
        internal,
        inRootContext,
        BootstrapObject,
        BootstrapSymbol,
        BootstrapSet,
        BootstrapRegExp,
        BootstrapError,
        BootstrapFinalizationRegistry,
      );
      lazyScripts[file] = true;
    } catch (thrown) {
      lazyScripts[file] = thrown;
      throw thrown;
    } finally {
      setAsyncContext(previous);
    }
  }
  function lazyBuiltin(names, files) {
    const last = files[files.length - 1];
    for (const name of names) {
      const placeholder = () => {
        for (let i = 0; i < files.length; i++) runLazyScript(files[i]);
        const factory = BUILTINS.get(name);
        if (factory === placeholder) throw new Error(`internal: ${last} did not register node:${name}`);
        return factory();
      };
      BUILTINS.set(name, placeholder);
    }
  }
  // tls and dns build on net's socket and address helpers (internal.net).
  lazyBuiltin(["net"], ["02_net.js"]);
  lazyBuiltin(["tls"], ["02_net.js", "02_tls.js"]);
  lazyBuiltin(["dns", "dns/promises"], ["02_net.js", "02_dns.js"]);
  lazyBuiltin(["assert", "assert/strict"], ["02_assert.js"]);
  Module.builtinModules = [...BUILTINS.keys()].sort();

  internal.Module = Module;
  internal.Buffer = Buffer;
  internal.EventEmitter = EventEmitter;
  internal.stream = stream;
  internal.path = path;
  internal.nodeError = nodeError;
  internal.partialModule = partialModule;
  internal.strict = strict;
  internal.shapeOf = shapeOf;
})(globalThis);
