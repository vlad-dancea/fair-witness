# The researcher writes the metadata for Zenodo's GitHub integration in their editor.
cat > analysis/.zenodo.json <<'JSON'
{
  "title": "Analysis code of the project Green roofs against urban heat in Vienna",
  "upload_type": "software",
  "description": "Python code that cleans the weather station and substrate sensor readings, joins them with the thermal drone imagery and the resident survey, and makes the figures of the publications.",
  "creators": [
    { "name": "Wimmer, Katharina", "affiliation": "TU Wien", "orcid": "0000-0003-4417-2290" },
    { "name": "Hofer, Markus", "affiliation": "TU Wien", "orcid": "0000-0002-3360-8874" }
  ],
  "license": "MIT",
  "keywords": ["urban heat", "green roofs", "python"],
  "grants": [{ "id": "10.13039/501100002428::PAT4471025" }]
}
JSON
wait_for_verdict

# An hour later they pull the repository's first commit from GitHub, where they picked a licence
# when they created it, and git writes its LICENSE file.
cat > analysis/LICENSE <<'TXT'
                    GNU GENERAL PUBLIC LICENSE
                       Version 3, 29 June 2007

 Copyright (C) 2007 Free Software Foundation, Inc. <https://fsf.org/>
 Everyone is permitted to copy and distribute verbatim copies
 of this license document, but changing it is not allowed.

                            Preamble

  The GNU General Public License is a free, copyleft license for
software and other kinds of works.

  The licenses for most software and other practical works are designed
to take away your freedom to share and change the works.  By contrast,
the GNU General Public License is intended to guarantee your freedom to
share and change all versions of a program--to make sure it remains free
software for all its users.  We, the Free Software Foundation, use the
GNU General Public License for most of our software; it applies also to
any other work released this way by its authors.  You can apply it to
your programs, too.

  When we speak of free software, we are referring to freedom, not
price.  Our General Public Licenses are designed to make sure that you
have the freedom to distribute copies of free software (and charge for
them if you wish), that you receive source code or can get it if you
want it, that you can change the software or use pieces of it in new
free programs, and that you know you can do these things.

  To protect your rights, we need to prevent others from denying you
these rights or asking you to surrender the rights.  Therefore, you have
certain responsibilities if you distribute copies of the software, or if
you modify it: responsibilities to respect the freedom of others.

  For example, if you distribute copies of such a program, whether
gratis or for a fee, you must pass on to the recipients the same
freedoms that you received.  You must make sure that they, too, receive
or can get the source code.  And you must show them these terms so they
know their rights.

                       TERMS AND CONDITIONS

  0. Definitions.

  "This License" refers to version 3 of the GNU General Public License.

  "Copyright" also means copyright-like laws that apply to other kinds of
works, such as semiconductor masks.

  "The Program" refers to any copyrightable work licensed under this
License.  Each licensee is addressed as "you".  "Licensees" and
"recipients" may be individuals or organizations.
TXT
wait_for_verdict
