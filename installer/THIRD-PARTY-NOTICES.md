# Third-party notices

`DiskMonitor.exe` is written in Rust and contains code from the open-source components below. Each is
used under the MIT licence (several are also offered under the Apache License 2.0 or the Unlicense; the
MIT terms are the ones chosen here). The C runtime is linked statically from Microsoft Visual C++,
whose licence permits this redistribution.

| Component | Version | Copyright |
|---|---|---|
| Rust standard library | 1.96.0 | The Rust Project Contributors |
| serde, serde_core | 1.0.230 | Erick Tryzelaar and David Tolnay |
| serde_json | 1.0.157 | Erick Tryzelaar and David Tolnay |
| itoa | 1.0.19 | David Tolnay |
| zmij | 1.0.23 | David Tolnay |
| memchr | 2.8.4 | 2015 Andrew Gallant |
| windows-sys, windows-link | 0.101.0 | Microsoft Corporation |

## MIT licence

```text
The MIT License (MIT)

Copyright (c) the copyright holders listed above

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
