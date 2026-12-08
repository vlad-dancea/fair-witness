# The researcher writes the metadata that Zenodo's GitHub integration reads, and the licence.
cat > analysis-code/.zenodo.json <<'EOF'
{
  "title": "SHIFTSLEEP analysis code",
  "version": "0.1.0",
  "upload_type": "software",
  "publication_date": "2026-12-07",
  "access_right": "open",
  "license": "MIT",
  "creators": [{ "name": "Hofer, Lena", "orcid": "0000-0002-4410-8817" }]
}
EOF
cat > analysis-code/LICENSE <<'EOF'
MIT License

Copyright (c) 2026 Lena Hofer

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
EOF
wait_for_verdict
