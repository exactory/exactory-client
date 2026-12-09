"""Submission and rendered readback controls for the US13 CLI contract."""

from __future__ import annotations

import contextlib
import copy
import html
import http.client
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import shlex
import stat
import tempfile
import unittest
import urllib.error
import urllib.parse
from pathlib import Path
from unittest.mock import patch

PUBLIC_ID = "656c336e-e892-4c47-80d2-a71d022f4116"
MATH_FIELDS = ["statement", "statementDetails", "motivation", "currentState", "resolutionCriteria"]
RENDERER = {"tokenizer": "exactory-math-text-v1", "katex_version": "0.18.4",
            "options": {"throwOnError": False, "maxSize": 10, "trust": False}}
HISTORICAL = (r"\big\langle Q_\sigma,\ \big\llbracket F_\sigma F_\sigma^{\mathsf T}"
              r"\big\rrbracket_\sigma\big\rangle,\qquad Q_\sigma\succeq0.")
CORRECTED = HISTORICAL.replace(r"\big\llbracket", r"\llbracket").replace(r"\big\rrbracket", r"\rrbracket")


# Unmodified KaTeX 0.18.4 output captured with node -e in apps/web.
# Options from apps/web/src/app/math-text.tsx: displayMode, throwOnError: false, maxSize: 10.
# Keep both modes as literal fixtures so these tests need no Node or KaTeX installation.
# Exact inline (tag, class, property, unit) inventory inside katex-html in all 20 fixtures:
# (span, "", margin-left, em), (span, "", margin-right, em), (span, "", top, em)
# (span, arraycolsep, width, em), (span, frac-line, border-bottom-width, em)
# (span, hide-tail, height, em), (span, hide-tail, min-width, em)
# (span, katex-strut, height, em), (span, katex-strut, vertical-align, em)
# (span, "mclose delimcenter", top, em), (span, "mopen delimcenter", top, em)
# (span, "mop op-symbol small-op", position, none), with the literal value relative
# (span, "mop op-symbol small-op", top, em), (span, mord, padding-left, em)
# (span, "mord mathnormal", margin-right, em), (span, "mord mathnormal mtight", margin-right, em)
# (span, mspace, margin-right, em), (span, pstrut, height, em)
# (span, svg-align, top, em), (span, vlist, height, em)
# Classless styled spans and svg-align spans are direct children of .vlist.
# Operator and delimiter top values are always 0em. No inline SVG styles occur.
# Radical SVG attributes are width="400em" and height="1.08em".
# Maximum ancestor L1 sums: top 5.55em, padding-left 0.833em, margin-left 0em,
# margin-right 0.2778em, vertical-align 1.3021em. No padding-right occurs.
# The maximum combined horizontal L1 sum is 0.9145em; vertical is 5.55em.
KATEX_0184_HTML = {
    ('x', False): (
        '<span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML"><semantics><mrow><mi>x</mi></mrow><annotation '
        'encoding="application/x-tex">x</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.4306em;"></span><span class="mord mathnormal">x</span></span></span></span>'
    ),
    ('x', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" '
        'display="block"><semantics><mrow><mi>x</mi></mrow><annotation '
        'encoding="application/x-tex">x</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.4306em;"></span><span class="mord '
        'mathnormal">x</span></span></span></span></span>'
    ),
    ('f', False): (
        '<span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML"><semantics><mrow><mi>f</mi></mrow><annotation '
        'encoding="application/x-tex">f</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.8889em;vertical-align:-0.1944em;"></span><span class="mord mathnormal" '
        'style="margin-right:0.1076em;">f</span></span></span></span>'
    ),
    ('f', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" '
        'display="block"><semantics><mrow><mi>f</mi></mrow><annotation '
        'encoding="application/x-tex">f</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.8889em;vertical-align:-0.1944em;"></span><span class="mord mathnormal" '
        'style="margin-right:0.1076em;">f</span></span></span></span></span>'
    ),
    ('x+1', False): (
        '<span class="katex"><span class="katex-mathml"><math xmlns="http://www.w3.org/1998/Math/MathML">'
        '<semantics><mrow><mi>x</mi><mo>+</mo><mn>1</mn></mrow><annotation '
        'encoding="application/x-tex">x+1</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.6667em;vertical-align:-0.0833em;"></span><span class="mord '
        'mathnormal">x</span><span class="mspace" style="margin-right:0.2222em;"></span><span '
        'class="mbin">+</span><span class="mspace" style="margin-right:0.2222em;"></span></span><span '
        'class="katex-base"><span class="katex-strut" style="height:0.6444em;"></span><span '
        'class="mord">1</span></span></span></span>'
    ),
    ('x+1', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" '
        'display="block"><semantics><mrow><mi>x</mi><mo>+</mo><mn>1</mn></mrow><annotation '
        'encoding="application/x-tex">x+1</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.6667em;vertical-align:-0.0833em;"></span><span class="mord '
        'mathnormal">x</span><span class="mspace" style="margin-right:0.2222em;"></span><span '
        'class="mbin">+</span><span class="mspace" style="margin-right:0.2222em;"></span></span><span '
        'class="katex-base"><span class="katex-strut" style="height:0.6444em;"></span><span '
        'class="mord">1</span></span></span></span></span>'
    ),
    ('x^2', False): (
        '<span class="katex"><span class="katex-mathml"><math xmlns="http://www.w3.org/1998/Math/MathML">'
        '<semantics><mrow><msup><mi>x</mi><mn>2</mn></msup></mrow><annotation '
        'encoding="application/x-tex">x^2</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.8141em;"></span><span class="mord"><span class="mord mathnormal">x</span><span '
        'class="msupsub"><span class="vlist-t"><span class="vlist-r"><span class="vlist" '
        'style="height:0.8141em;"><span style="top:-3.063em;margin-right:0.05em;"><span class="pstrut" '
        'style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 mtight"><span '
        'class="mord '
        'mtight">2</span></span></span></span></span></span></span></span></span></span></span>'
    ),
    ('x^2', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" '
        'display="block"><semantics><mrow><msup><mi>x</mi><mn>2</mn></msup></mrow><annotation '
        'encoding="application/x-tex">x^2</annotation></semantics></math></span><span class="katex-html" '
        'aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.8641em;"></span><span class="mord"><span class="mord mathnormal">x</span><span '
        'class="msupsub"><span class="vlist-t"><span class="vlist-r"><span class="vlist" '
        'style="height:0.8641em;"><span style="top:-3.113em;margin-right:0.05em;"><span class="pstrut" '
        'style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 mtight"><span '
        'class="mord '
        'mtight">2</span></span></span></span></span></span></span></span></span></span></span></span>'
    ),
    ('\\frac{1}{2}', False): (
        '<span class="katex"><span class="katex-mathml"><math xmlns="http://www.w3.org/1998/Math/MathML">'
        '<semantics><mrow><mfrac><mn>1</mn><mn>2</mn></mfrac></mrow><annotation '
        'encoding="application/x-tex">\\frac{1}{2}</annotation></semantics></math></span><span '
        'class="katex-html" aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:1.1901em;vertical-align:-0.345em;"></span><span class="mord"><span class="mopen '
        'nulldelimiter"></span><span class="mfrac"><span class="vlist-t vlist-t2"><span '
        'class="vlist-r"><span class="vlist" style="height:0.8451em;"><span style="top:-2.655em;"><span '
        'class="pstrut" style="height:3em;"></span><span class="katex-sizing reset-size6 size3 '
        'mtight"><span class="mord mtight"><span class="mord mtight">2</span></span></span></span><span '
        'style="top:-3.23em;"><span class="pstrut" style="height:3em;"></span><span class="frac-line" '
        'style="border-bottom-width:0.04em;"></span></span><span style="top:-3.394em;"><span '
        'class="pstrut" style="height:3em;"></span><span class="katex-sizing reset-size6 size3 '
        'mtight"><span class="mord mtight"><span class="mord '
        'mtight">1</span></span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.345em;"><span></span></span></span></span></span><span class="mclose '
        'nulldelimiter"></span></span></span></span></span>'
    ),
    ('\\frac{1}{2}', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" '
        'display="block"><semantics><mrow><mfrac><mn>1</mn><mn>2</mn></mfrac></mrow><annotation '
        'encoding="application/x-tex">\\frac{1}{2}</annotation></semantics></math></span><span '
        'class="katex-html" aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:2.0074em;vertical-align:-0.686em;"></span><span class="mord"><span class="mopen '
        'nulldelimiter"></span><span class="mfrac"><span class="vlist-t vlist-t2"><span '
        'class="vlist-r"><span class="vlist" style="height:1.3214em;"><span style="top:-2.314em;"><span '
        'class="pstrut" style="height:3em;"></span><span class="mord"><span '
        'class="mord">2</span></span></span><span style="top:-3.23em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="frac-line" style="border-bottom-'
        'width:0.04em;"></span></span><span style="top:-3.677em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span '
        'class="mord">1</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.686em;"><span></span></span></span></span></span><span class="mclose '
        'nulldelimiter"></span></span></span></span></span></span>'
    ),
    ('\\sum_{k=1}^{n} \\sqrt{a_k}', False): (
        '<span class="katex"><span class="katex-mathml"><math xmlns="http://www.w3.org/1998/Math/MathML">'
        '<semantics><mrow><msubsup><mo>∑</mo><mrow><mi>k</mi><mo>=</mo><mn>1</mn></mrow><mi>n</mi></msubs'
        'up><msqrt><msub><mi>a</mi><mi>k</mi></msub></msqrt></mrow><annotation '
        'encoding="application/x-tex">\\sum_{k=1}^{n} '
        '\\sqrt{a_k}</annotation></semantics></math></span><span class="katex-html" aria-'
        'hidden="true"><span class="katex-base"><span class="katex-strut" style="height:1.119em;vertical-'
        'align:-0.3147em;"></span><span class="mop"><span class="mop op-symbol small-op" '
        'style="position:relative;top:0em;">∑</span><span class="msupsub"><span class="vlist-t '
        'vlist-t2"><span class="vlist-r"><span class="vlist" style="height:0.8043em;"><span '
        'style="top:-2.4003em;margin-left:0em;margin-right:0.05em;"><span class="pstrut" '
        'style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 mtight"><span '
        'class="mord mtight"><span class="mord mathnormal mtight" style="margin-'
        'right:0.0315em;">k</span><span class="mrel mtight">=</span><span class="mord '
        'mtight">1</span></span></span></span><span style="top:-3.2029em;margin-right:0.05em;"><span '
        'class="pstrut" style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 '
        'mtight"><span class="mord mtight"><span class="mord mathnormal '
        'mtight">n</span></span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.2997em;"><span></span></span></span></span></span></span><span class="mspace" '
        'style="margin-right:0.1667em;"></span><span class="mord sqrt"><span class="vlist-t '
        'vlist-t2"><span class="vlist-r"><span class="vlist" style="height:0.7253em;"><span class="svg-'
        'align" style="top:-3em;"><span class="pstrut" style="height:3em;"></span><span class="mord" '
        'style="padding-left:0.833em;"><span class="mord"><span class="mord mathnormal">a</span><span '
        'class="msupsub"><span class="vlist-t vlist-t2"><span class="vlist-r"><span class="vlist" '
        'style="height:0.3361em;"><span style="top:-2.55em;margin-left:0em;margin-right:0.05em;"><span '
        'class="pstrut" style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 '
        'mtight"><span class="mord mathnormal mtight" style="margin-'
        'right:0.0315em;">k</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.15em;"><span></span></span></span></span></span></span></span></span><span '
        'style="top:-2.6853em;"><span class="pstrut" style="height:3em;"></span><span class="hide-tail" '
        'style="min-width:0.853em;height:1.08em;"><svg xmlns="http://www.w3.org/2000/svg" width="400em" '
        'height="1.08em" viewBox="0 0 400000 1080" preserveAspectRatio="xMinYMin slice"><path d="M95,702\n'
        'c-2.7,0,-7.17,-2.7,-13.5,-8c-5.8,-5.3,-9.5,-10,-9.5,-14\n'
        'c0,-2,0.3,-3.3,1,-4c1.3,-2.7,23.83,-20.7,67.5,-54\n'
        'c44.2,-33.3,65.8,-50.3,66.5,-51c1.3,-1.3,3,-2,5,-2c4.7,0,8.7,3.3,12,10\n'
        's173,378,173,378c0.7,0,35.3,-71,104,-213c68.7,-142,137.5,-285,206.5,-429\n'
        'c69,-144,104.5,-217.7,106.5,-221\nl0 -0\nc5.3,-9.3,12,-14,20,-14\nH400000v40H845.2724\n'
        's-225.272,467,-225.272,467s-235,486,-235,486c-2.7,4.7,-9,7,-19,7\n'
        'c-6,0,-10,-1,-12,-3s-194,-422,-194,-422s-65,47,-65,47z\nM834 '
        '80h400000v40h-400000z"/></svg></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.3147em;"><span></span></span></span></span></span></span></span></span>'
    ),
    ('\\sum_{k=1}^{n} \\sqrt{a_k}', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" display="block"><semantics><mrow><munderover><mo>∑</m'
        'o><mrow><mi>k</mi><mo>=</mo><mn>1</mn></mrow><mi>n</mi></munderover><msqrt><msub><mi>a</mi><mi>k'
        '</mi></msub></msqrt></mrow><annotation encoding="application/x-tex">\\sum_{k=1}^{n} '
        '\\sqrt{a_k}</annotation></semantics></math></span><span class="katex-html" aria-'
        'hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:2.9535em;vertical-align:-1.3021em;"></span><span class="mop op-limits"><span '
        'class="vlist-t vlist-t2"><span class="vlist-r"><span class="vlist" '
        'style="height:1.6514em;"><span style="top:-1.8479em;margin-left:0em;"><span class="pstrut" '
        'style="height:3.05em;"></span><span class="katex-sizing reset-size6 size3 mtight"><span '
        'class="mord mtight"><span class="mord mathnormal mtight" style="margin-'
        'right:0.0315em;">k</span><span class="mrel mtight">=</span><span class="mord '
        'mtight">1</span></span></span></span><span style="top:-3.05em;"><span class="pstrut" '
        'style="height:3.05em;"></span><span><span class="mop op-symbol large-'
        'op">∑</span></span></span><span style="top:-4.3em;margin-left:0em;"><span class="pstrut" '
        'style="height:3.05em;"></span><span class="katex-sizing reset-size6 size3 mtight"><span '
        'class="mord mtight"><span class="mord mathnormal '
        'mtight">n</span></span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:1.3021em;"><span></span></span></span></span></span><span class="mspace" '
        'style="margin-right:0.1667em;"></span><span class="mord sqrt"><span class="vlist-t '
        'vlist-t2"><span class="vlist-r"><span class="vlist" style="height:0.7742em;"><span class="svg-'
        'align" style="top:-3em;"><span class="pstrut" style="height:3em;"></span><span class="mord" '
        'style="padding-left:0.833em;"><span class="mord"><span class="mord mathnormal">a</span><span '
        'class="msupsub"><span class="vlist-t vlist-t2"><span class="vlist-r"><span class="vlist" '
        'style="height:0.3361em;"><span style="top:-2.55em;margin-left:0em;margin-right:0.05em;"><span '
        'class="pstrut" style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 '
        'mtight"><span class="mord mathnormal mtight" style="margin-'
        'right:0.0315em;">k</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.15em;"><span></span></span></span></span></span></span></span></span><span '
        'style="top:-2.7342em;"><span class="pstrut" style="height:3em;"></span><span class="hide-tail" '
        'style="min-width:0.853em;height:1.08em;"><svg xmlns="http://www.w3.org/2000/svg" width="400em" '
        'height="1.08em" viewBox="0 0 400000 1080" preserveAspectRatio="xMinYMin slice"><path d="M95,702\n'
        'c-2.7,0,-7.17,-2.7,-13.5,-8c-5.8,-5.3,-9.5,-10,-9.5,-14\n'
        'c0,-2,0.3,-3.3,1,-4c1.3,-2.7,23.83,-20.7,67.5,-54\n'
        'c44.2,-33.3,65.8,-50.3,66.5,-51c1.3,-1.3,3,-2,5,-2c4.7,0,8.7,3.3,12,10\n'
        's173,378,173,378c0.7,0,35.3,-71,104,-213c68.7,-142,137.5,-285,206.5,-429\n'
        'c69,-144,104.5,-217.7,106.5,-221\nl0 -0\nc5.3,-9.3,12,-14,20,-14\nH400000v40H845.2724\n'
        's-225.272,467,-225.272,467s-235,486,-235,486c-2.7,4.7,-9,7,-19,7\n'
        'c-6,0,-10,-1,-12,-3s-194,-422,-194,-422s-65,47,-65,47z\nM834 '
        '80h400000v40h-400000z"/></svg></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.2658em;"><span></span></span></span></span></span></span></span></span></span>'
    ),
    ('\\binom{n}{k}', False): (
        '<span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML"><semantics><mrow><mo fence="true">(</mo><mfrac '
        'linethickness="0px"><mi>n</mi><mi>k</mi></mfrac><mo fence="true">)</mo></mrow><annotation '
        'encoding="application/x-tex">\\binom{n}{k}</annotation></semantics></math></span><span '
        'class="katex-html" aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:1.2em;vertical-align:-0.35em;"></span><span class="mord"><span class="mopen '
        'delimcenter" style="top:0em;"><span class="delimsizing size1">(</span></span><span '
        'class="mfrac"><span class="vlist-t vlist-t2"><span class="vlist-r"><span class="vlist" '
        'style="height:0.7454em;"><span style="top:-2.355em;"><span class="pstrut" '
        'style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 mtight"><span '
        'class="mord mtight"><span class="mord mathnormal mtight" style="margin-'
        'right:0.0315em;">k</span></span></span></span><span style="top:-3.144em;"><span class="pstrut" '
        'style="height:2.7em;"></span><span class="katex-sizing reset-size6 size3 mtight"><span '
        'class="mord mtight"><span class="mord mathnormal '
        'mtight">n</span></span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.345em;"><span></span></span></span></span></span><span class="mclose '
        'delimcenter" style="top:0em;"><span class="delimsizing '
        'size1">)</span></span></span></span></span></span>'
    ),
    ('\\binom{n}{k}', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" display="block"><semantics><mrow><mo '
        'fence="true">(</mo><mfrac linethickness="0px"><mi>n</mi><mi>k</mi></mfrac><mo '
        'fence="true">)</mo></mrow><annotation '
        'encoding="application/x-tex">\\binom{n}{k}</annotation></semantics></math></span><span '
        'class="katex-html" aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:2.4em;vertical-align:-0.95em;"></span><span class="mord"><span class="mopen '
        'delimcenter" style="top:0em;"><span class="delimsizing size3">(</span></span><span '
        'class="mfrac"><span class="vlist-t vlist-t2"><span class="vlist-r"><span class="vlist" '
        'style="height:1.1076em;"><span style="top:-2.314em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord mathnormal" style="margin-'
        'right:0.0315em;">k</span></span></span><span style="top:-3.677em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">n</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.686em;"><span></span></span></span></span></span><span class="mclose '
        'delimcenter" style="top:0em;"><span class="delimsizing '
        'size3">)</span></span></span></span></span></span></span>'
    ),
    ('\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}', False): (
        '<span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML"><semantics><mrow><mo fence="true">(</mo><mtable '
        'rowspacing="0.16em" columnalign="center center" columnspacing="1em"><mtr><mtd><mstyle '
        'scriptlevel="0" displaystyle="false"><mi>a</mi></mstyle></mtd><mtd><mstyle scriptlevel="0" '
        'displaystyle="false"><mi>b</mi></mstyle></mtd></mtr><mtr><mtd><mstyle scriptlevel="0" '
        'displaystyle="false"><mi>c</mi></mstyle></mtd><mtd><mstyle scriptlevel="0" '
        'displaystyle="false"><mi>d</mi></mstyle></mtd></mtr></mtable><mo '
        'fence="true">)</mo></mrow><annotation encoding="application/x-tex">\\begin{pmatrix} a &amp; b \\\\ '
        'c &amp; d \\end{pmatrix}</annotation></semantics></math></span><span class="katex-html" aria-'
        'hidden="true"><span class="katex-base"><span class="katex-strut" style="height:2.4em;vertical-'
        'align:-0.95em;"></span><span class="minner"><span class="mopen delimcenter" '
        'style="top:0em;"><span class="delimsizing size3">(</span></span><span class="mord"><span '
        'class="mtable"><span class="col-align-c"><span class="vlist-t vlist-t2"><span '
        'class="vlist-r"><span class="vlist" style="height:1.45em;"><span style="top:-3.61em;"><span '
        'class="pstrut" style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">a</span></span></span><span style="top:-2.41em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">c</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.95em;"><span></span></span></span></span></span><span class="arraycolsep" '
        'style="width:0.5em;"></span><span class="arraycolsep" style="width:0.5em;"></span><span '
        'class="col-align-c"><span class="vlist-t vlist-t2"><span class="vlist-r"><span class="vlist" '
        'style="height:1.45em;"><span style="top:-3.61em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">b</span></span></span><span style="top:-2.41em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">d</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.95em;"><span></span></span></span></span></span></span></span><span '
        'class="mclose delimcenter" style="top:0em;"><span class="delimsizing '
        'size3">)</span></span></span></span></span></span>'
    ),
    ('\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" display="block"><semantics><mrow><mo '
        'fence="true">(</mo><mtable rowspacing="0.16em" columnalign="center center" '
        'columnspacing="1em"><mtr><mtd><mstyle scriptlevel="0" '
        'displaystyle="false"><mi>a</mi></mstyle></mtd><mtd><mstyle scriptlevel="0" '
        'displaystyle="false"><mi>b</mi></mstyle></mtd></mtr><mtr><mtd><mstyle scriptlevel="0" '
        'displaystyle="false"><mi>c</mi></mstyle></mtd><mtd><mstyle scriptlevel="0" '
        'displaystyle="false"><mi>d</mi></mstyle></mtd></mtr></mtable><mo '
        'fence="true">)</mo></mrow><annotation encoding="application/x-tex">\\begin{pmatrix} a &amp; b \\\\ '
        'c &amp; d \\end{pmatrix}</annotation></semantics></math></span><span class="katex-html" aria-'
        'hidden="true"><span class="katex-base"><span class="katex-strut" style="height:2.4em;vertical-'
        'align:-0.95em;"></span><span class="minner"><span class="mopen delimcenter" '
        'style="top:0em;"><span class="delimsizing size3">(</span></span><span class="mord"><span '
        'class="mtable"><span class="col-align-c"><span class="vlist-t vlist-t2"><span '
        'class="vlist-r"><span class="vlist" style="height:1.45em;"><span style="top:-3.61em;"><span '
        'class="pstrut" style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">a</span></span></span><span style="top:-2.41em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">c</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.95em;"><span></span></span></span></span></span><span class="arraycolsep" '
        'style="width:0.5em;"></span><span class="arraycolsep" style="width:0.5em;"></span><span '
        'class="col-align-c"><span class="vlist-t vlist-t2"><span class="vlist-r"><span class="vlist" '
        'style="height:1.45em;"><span style="top:-3.61em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">b</span></span></span><span style="top:-2.41em;"><span class="pstrut" '
        'style="height:3em;"></span><span class="mord"><span class="mord '
        'mathnormal">d</span></span></span></span><span class="vlist-s">\u200b</span></span><span '
        'class="vlist-r"><span class="vlist" '
        'style="height:0.95em;"><span></span></span></span></span></span></span></span><span '
        'class="mclose delimcenter" style="top:0em;"><span class="delimsizing '
        'size3">)</span></span></span></span></span></span></span>'
    ),
    ('\\mathbb{R}', False): (
        '<span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML"><semantics><mrow><mi mathvariant="double-'
        'struck">R</mi></mrow><annotation '
        'encoding="application/x-tex">\\mathbb{R}</annotation></semantics></math></span><span '
        'class="katex-html" aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.6889em;"></span><span class="mord mathbb">R</span></span></span></span>'
    ),
    ('\\mathbb{R}', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" display="block"><semantics><mrow><mi '
        'mathvariant="double-struck">R</mi></mrow><annotation '
        'encoding="application/x-tex">\\mathbb{R}</annotation></semantics></math></span><span '
        'class="katex-html" aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.6889em;"></span><span class="mord mathbb">R</span></span></span></span></span>'
    ),
    ('\\text{if } n \\ge 1', False): (
        '<span class="katex"><span class="katex-mathml"><math xmlns="http://www.w3.org/1998/Math/MathML">'
        '<semantics><mrow><mtext>if\xa0</mtext><mi>n</mi><mo>≥</mo><mn>1</mn></mrow><annotation '
        'encoding="application/x-tex">\\text{if } n \\ge 1</annotation></semantics></math></span><span '
        'class="katex-html" aria-hidden="true"><span class="katex-base"><span class="katex-strut" '
        'style="height:0.8304em;vertical-align:-0.136em;"></span><span class="mord text"><span '
        'class="mord">if\xa0</span></span><span class="mord mathnormal">n</span><span class="mspace" '
        'style="margin-right:0.2778em;"></span><span class="mrel">≥</span><span class="mspace" '
        'style="margin-right:0.2778em;"></span></span><span class="katex-base"><span class="katex-strut" '
        'style="height:0.6444em;"></span><span class="mord">1</span></span></span></span>'
    ),
    ('\\text{if } n \\ge 1', True): (
        '<span class="katex-display"><span class="katex"><span class="katex-mathml"><math '
        'xmlns="http://www.w3.org/1998/Math/MathML" display="block"><semantics><mrow><mtext>if\xa0</mtext><m'
        'i>n</mi><mo>≥</mo><mn>1</mn></mrow><annotation encoding="application/x-tex">\\text{if } n \\ge '
        '1</annotation></semantics></math></span><span class="katex-html" aria-hidden="true"><span '
        'class="katex-base"><span class="katex-strut" style="height:0.8304em;vertical-'
        'align:-0.136em;"></span><span class="mord text"><span class="mord">if\xa0</span></span><span '
        'class="mord mathnormal">n</span><span class="mspace" style="margin-right:0.2778em;"></span><span'
        ' class="mrel">≥</span><span class="mspace" style="margin-right:0.2778em;"></span></span><span '
        'class="katex-base"><span class="katex-strut" style="height:0.6444em;"></span><span '
        'class="mord">1</span></span></span></span></span>'
    ),
}

def fixture_formulas(text):
    """Produce transport fixtures, independently of the CLI's report validator."""
    formulas, position = [], 0
    pattern = re.compile(r"\$\$([^$]+)\$\$|\$([^$\n]+)\$")
    while True:
        match = pattern.search(text, position)
        if match is None:
            return formulas
        display = match.group(1) is not None
        expression = match.group(1) if display else match.group(2)
        trimmed = expression.strip(" \t\n\r\v\f\u00a0\ufeff")
        if not trimmed or (not display and trimmed != expression):
            position = match.start() + 1
            continue
        formulas.append({"tex": trimmed, "display": display,
                         "start": len(text[:match.start()].encode("utf-16-le")) // 2,
                         "end": len(text[:match.end()].encode("utf-16-le")) // 2})
        position = match.end()


def preflight_report(body):
    fields = MATH_FIELDS + (["changesIfResolved"] if "changesIfResolved" in body else [])
    return {"protocol": "exactory-math-render-preflight-v1", "renderer": copy.deepcopy(RENDERER),
            "math_fields": fields, "unsupported_fields": [], "valid": True, "errors": [],
            "fields": {field: {"present": field in body,
                               "formulas": fixture_formulas(body.get(field, ""))} for field in fields}}


def public_detail(body, public_id=PUBLIC_ID):
    detail = {field: body[field] for field in ("title", "area", "statement", "motivation", "currentState",
                                              "resolutionCriteria", "citations")}
    detail.update(id=public_id, status="open", removed=False, statementDetails=body.get("statementDetails"))
    if "changesIfResolved" in body:
        detail["changesIfResolved"] = body["changesIfResolved"]
    return detail


def public_html(body, public_id=PUBLIC_ID):
    report = preflight_report(body)
    page = [f'<main data-math-problem-id="{html.escape(public_id)}" '
            f'data-math-renderer="{html.escape(json.dumps(RENDERER), quote=True)}">',
            f'<h1>{html.escape(body["title"])}</h1>']
    for field, entry in report["fields"].items():
        if not entry["present"]:
            continue
        page.append(f'<section data-math-field="{field}">')
        page.append(html.escape(re.sub(r"\$\$[^$]+\$\$|\$[^$\n]+\$", "", body[field])))
        for formula in entry["formulas"]:
            if formula["display"]:
                page.append('<span class="katex-display">')
            page.append('<span class="katex"><span class="katex-mathml"><math><semantics><mrow><mi>x</mi></mrow>'
                        '<annotation encoding="application/x-tex">' + html.escape(formula["tex"]) +
                        '</annotation></semantics></math></span><span class="katex-html" '
                        'aria-hidden="true">rendered</span></span>')
            if formula["display"]:
                page.append('</span>')
        page.append('</section>')
    return ''.join(page) + '</main>'


def page_with_attribute(page, target, attribute):
    if attribute.startswith('class="') and 'class="' in target:
        replacement = target[:-1] + " " + attribute[len('class="'):]
    else:
        replacement = target + " " + attribute + " "
    return page.replace(target, replacement, 1)


class _FakeResponse(io.BytesIO):
    def __init__(self, body, status=200):
        super().__init__(body)
        self.status = status

    def getcode(self):
        return self.status


def _load_cli():
    path = Path(__file__).resolve().parents[1] / "bin" / "exactory"
    loader = importlib.machinery.SourceFileLoader("us13_exactory_cli", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class TestMathPreflightCli(unittest.TestCase):
    def setUp(self):
        self.cli = _load_cli()
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.receipt = self.root / "receipt.json"
        environment = patch.dict(os.environ, {"EXACTORY_API_KEY": "us13-private-test-key",
                                              "EXACTORY_API_URL": "https://api.test",
                                              "XDG_STATE_HOME": str(self.root / "state")})
        environment.start()
        self.addCleanup(environment.stop)
        self.sent = []
        self.body = None
        self.report_change = lambda report: report
        self.detail_change = lambda detail: detail
        self.html_change = lambda page: page
        self.creation = {"id": PUBLIC_ID}
        self.preflight_status = 200
        self.page_status = 200
        self.citations = self.root / "citations.json"
        self.citations.write_text(json.dumps([{"citation": "An independently checked source.",
                                             "locator": "https://example.org/source"}]))
        transport = patch.object(self.cli, "open_url_within_origin", self.answer)
        transport.start()
        self.addCleanup(transport.stop)

    def argv(self, *extra, receipt=True, expression=CORRECTED):
        args = ["post-problem", "--title", "A mathematical problem", "--area", "math.CO",
                "--statement", "s" * 60 + "\n---\n$$" + expression + "$$",
                "--motivation", "m" * 120, "--current-state", "c" * 120,
                "--resolution-criteria", "r" * 60, "--citations-file", str(self.citations), *extra]
        return args + (["--receipt-file", str(self.receipt)] if receipt else [])

    def run_cli(self, argv, code=0):
        args = self.cli._build_parser().parse_args(argv)
        self.cli._API_BASE_URL = self.cli._read_checked_api_base_url()
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            if code:
                with self.assertRaises(SystemExit) as caught:
                    args.handler(args)
                self.assertEqual(caught.exception.code, code)
            else:
                args.handler(args)
        return out.getvalue(), err.getvalue()

    def answer(self, request, timeout=None):
        self.sent.append(request)
        path = urllib.parse.urlsplit(request.full_url).path
        if request.get_method() == "POST" and path.endswith("/preflight"):
            self.body = json.loads(request.data)
            if self.preflight_status != 200:
                raise urllib.error.HTTPError(request.full_url, self.preflight_status, "unavailable", {}, io.BytesIO(b'{}'))
            return _FakeResponse(json.dumps(self.report_change(preflight_report(self.body))).encode())
        if request.get_method() == "POST":
            self.assertEqual(path, "/api/v1/math-problems")
            if self.body is not None:
                self.assertEqual(json.loads(request.data), self.body)
            return _FakeResponse(json.dumps(self.creation).encode(), 201)
        if path.startswith("/api/v1/math-problems/"):
            return _FakeResponse(json.dumps(self.detail_change(public_detail(self.body))).encode())
        self.assertEqual(path, "/math/" + PUBLIC_ID)
        return _FakeResponse(self.html_change(public_html(self.body)).encode(), self.page_status)

    def creation_count(self):
        return sum(request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path ==
                   "/api/v1/math-problems" for request in self.sent)

    def retry(self, code=0, public_id=PUBLIC_ID):
        return self.run_cli(["verify-problem", public_id, "--receipt-file", str(self.receipt)], code)

    def test_render_failure_retains_id_then_get_only_retry_never_recreates(self):
        diagnostic = "ParseError: Invalid delimiter type 'htmlmathml'"
        self.html_change = lambda page: page.replace('<span class="katex">',
            '<span class="katex-error" title="ParseError: Invalid delimiter type &#39;htmlmathml&#39;">' +
            html.escape(HISTORICAL) + '</span><span class="katex">', 1)
        out, err = self.run_cli(self.argv(), 1)
        self.assertEqual(json.loads(out), self.creation)
        self.assertIn(diagnostic, err)
        self.assertIn(HISTORICAL, err)
        self.assertIn("statementDetails", err)
        self.assertIn(PUBLIC_ID, err)
        self.assertIn("Do not post", err)
        saved = json.loads(self.receipt.read_text())
        self.assertEqual(saved["public_id"], PUBLIC_ID)
        self.assertEqual(saved["submission_state"], "created")
        self.assertEqual(saved["verification"]["status"], "failed")
        self.html_change = lambda page: page
        start = len(self.sent)
        self.retry()
        self.assertTrue(all(request.get_method() == "GET" for request in self.sent[start:]))
        self.assertEqual(self.creation_count(), 1)
        self.assertEqual(json.loads(self.receipt.read_text())["verification"]["status"], "verified")

    def test_historical_preflight_error_stops_before_creation(self):
        def invalid(report):
            report.update(valid=False, errors=[{"field": "statementDetails", "formula_index": 0,
                          "expression": HISTORICAL, "diagnostic": "Invalid delimiter type 'htmlmathml'"}])
            return report
        self.report_change = invalid
        _, err = self.run_cli(self.argv(expression=HISTORICAL, receipt=False), 1)
        self.assertIn("htmlmathml", err)
        self.assertEqual(self.creation_count(), 0)

    def test_unsupported_sixth_field_is_refused_before_creation(self):
        self.report_change = lambda report: dict(report, unsupported_fields=["changesIfResolved"], valid=False)
        _, err = self.run_cli(self.argv("--changes-if-resolved", "x" * 100), 1)
        self.assertIn("changesIfResolved", err)
        self.assertEqual(self.creation_count(), 0)

    def test_unavailable_preflight_is_refused_before_creation(self):
        self.preflight_status = 404
        self.run_cli(self.argv(), 1)
        self.assertEqual(self.creation_count(), 0)

    def test_malformed_or_incompatible_reports_fail_closed(self):
        mutations = [lambda r: dict(r, protocol="unknown"), lambda r: dict(r, valid=1),
                     lambda r: dict(r, fields={}), lambda r: dict(r, renderer={}),
                     lambda r: dict(r, renderer=dict(RENDERER, katex_version="0.19.0")),
                     lambda r: dict(r, unsupported_fields=["changesIfResolved"]),
                     lambda r: dict(r, math_fields=r["math_fields"][:-1]),
                     lambda r: dict(r, fields=dict(r["fields"], statementDetails={"present": True, "formulas": []}))]
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                self.report_change = mutation
                self.run_cli(self.argv(), 1)
                self.assertEqual(self.creation_count(), 0)

    def test_json_comparisons_preserve_every_historical_field_and_presence(self):
        self.creation["changesIfResolved"] = "x" * 100
        self.run_cli(self.argv("--changes-if-resolved", "x" * 100))
        for field in ("id", "title", "statement", "statementDetails", "area", "status", "removed", "motivation",
                      "currentState", "resolutionCriteria", "changesIfResolved", "citations"):
            for replacement in (None, "", "changed", "missing"):
                with self.subTest(field=field, replacement=replacement):
                    def mismatch(detail):
                        if replacement == "missing":
                            detail.pop(field)
                        else:
                            detail[field] = replacement
                        return detail
                    self.detail_change = mismatch
                    _, err = self.retry(1)
                    self.assertIn(field, err)
        self.assertEqual(self.creation_count(), 1)

    def test_script_style_template_hidden_and_escaped_errors_do_not_count(self):
        self.html_change = lambda page: page + (
            '<script>"<span class=\"katex-error\">fake</span>"</script>'
            '<style>.katex-error { font-weight:bold }</style><template><span class="katex-error">fake</span></template>'
            '<div hidden><span class="katex-error">fake</span></div>'
            '<div style="display: none"><span class="katex-error">fake</span></div>'
            '&lt;span class="katex-error"&gt;example&lt;/span&gt;')
        self.run_cli(self.argv())

    def test_missing_hidden_or_wrong_formula_containers_are_unverifiable(self):
        mutations = [lambda page: page.replace('data-math-field="statementDetails"', 'data-other="statementDetails"'),
                     lambda page: page.replace('<span class="katex">', '<span class="unrendered">'),
                     lambda page: page.replace('data-math-field="statementDetails"', 'hidden data-math-field="statementDetails"'),
                     lambda page: page.replace(html.escape(CORRECTED), "x+y"),
                     lambda page: page.replace('class="katex-display"', 'class="inline"')]
        self.run_cli(self.argv())
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                self.html_change = mutation
                self.retry(1)

    def test_page_identity_visible_title_renderer_and_http_status_are_required(self):
        self.run_cli(self.argv())
        for mutation in (lambda page: page.replace(PUBLIC_ID, "wrong"),
                         lambda page: page.replace('<h1>', '<h1 hidden>'),
                         lambda page: page.replace('0.18.4', '0.19.0')):
            self.html_change = mutation
            self.retry(1)
        self.html_change = lambda page: page
        self.page_status = 503
        self.retry(1)

    def test_retry_rejects_changed_origin_or_id_without_any_request(self):
        self.run_cli(self.argv())
        count = len(self.sent)
        self.retry(1, "other-id")
        with patch.dict(os.environ, {"EXACTORY_API_URL": "https://elsewhere.test"}):
            self.retry(1)
        self.assertEqual(len(self.sent), count)

    def test_public_html_has_no_authorization_and_receipt_contains_no_key_or_header(self):
        self.run_cli(self.argv())
        public = [request for request in self.sent if '/math/' in request.full_url]
        self.assertEqual(len(public), 1)
        self.assertIsNone(public[0].get_header("Authorization"))
        saved = self.receipt.read_text()
        self.assertNotIn("us13-private-test-key", saved)
        self.assertNotIn("Authorization", saved)
        self.assertEqual(json.loads(saved)["payload"], self.body)

    def test_default_receipt_uses_state_directory_and_refuses_reuse(self):
        self.run_cli(self.argv(receipt=False))
        receipts = list((self.root / "state" / "exactory" / "math-posts").glob('*.json'))
        self.assertEqual(len(receipts), 1)
        self.assertEqual(json.loads(receipts[0].read_text())["public_id"], PUBLIC_ID)
        self.receipt = receipts[0]
        self.run_cli(self.argv(), 1)
        self.assertEqual(self.creation_count(), 1)

    def test_receipt_storage_failure_before_send_creates_nothing(self):
        with patch.object(self.cli.os, "replace", side_effect=OSError("storage unavailable")):
            self.run_cli(self.argv(), 1)
        self.assertEqual(self.creation_count(), 0)

    def test_new_receipt_ancestors_are_all_durable_before_creation(self):
        fsync = self.cli.os.fsync
        for use_default in (False, True):
            with self.subTest(use_default=use_default):
                self.receipt = self.root / "new" / "nested" / "receipts" / "receipt.json"
                parent = (self.root / "state" / "exactory" / "math-posts" if use_default
                          else self.receipt.parent)
                directories = [parent, parent.parent, parent.parent.parent, self.root]
                synced = set()

                def sync(descriptor):
                    info = os.fstat(descriptor)
                    if stat.S_ISDIR(info.st_mode):
                        synced.add((info.st_dev, info.st_ino))
                    return fsync(descriptor)

                def answer(request, timeout=None):
                    if request.get_method() == "POST" and request.full_url.endswith("/math-problems"):
                        for directory in directories:
                            info = directory.stat()
                            self.assertIn((info.st_dev, info.st_ino), synced, str(directory))
                        for directory in directories[:-1]:
                            self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
                    return self.answer(request, timeout)

                with patch.object(self.cli.os, "fsync", side_effect=sync), patch.object(
                        self.cli, "open_url_within_origin", answer):
                    self.run_cli(self.argv(receipt=not use_default))

    def test_ancestor_sync_failure_prevents_creation(self):
        self.receipt = self.root / "new" / "nested" / "receipt.json"
        fsync = self.cli.os.fsync
        existing = self.root.stat()

        def sync(descriptor):
            info = os.fstat(descriptor)
            if (info.st_dev, info.st_ino) == (existing.st_dev, existing.st_ino):
                raise OSError("ancestor sync failed")
            return fsync(descriptor)

        with patch.object(self.cli.os, "fsync", side_effect=sync):
            _, err = self.run_cli(self.argv(), 1)
        self.assertIn("ancestor sync failed", err)
        self.assertIn("No creation request was sent", err)
        self.assertEqual(self.creation_count(), 0)

    def test_retry_syncs_previously_failed_ancestors_before_creation(self):
        fsync = self.cli.os.fsync
        for use_default in (False, True):
            with self.subTest(use_default=use_default):
                self.receipt = self.root / "retry" / "nested" / "receipt.json"
                anchor = self.root.stat()
                synced = set()
                before = self.creation_count()

                def fail_parent(descriptor):
                    info = os.fstat(descriptor)
                    if (info.st_dev, info.st_ino) == (anchor.st_dev, anchor.st_ino):
                        raise OSError("parent sync failed")
                    return fsync(descriptor)

                with patch.object(self.cli.os, "fsync", side_effect=fail_parent):
                    _, err = self.run_cli(self.argv(receipt=not use_default), 1)
                self.assertIn("parent sync failed", err)
                self.assertEqual(self.creation_count(), before)

                def sync(descriptor):
                    result = fsync(descriptor)
                    info = os.fstat(descriptor)
                    if stat.S_ISDIR(info.st_mode):
                        synced.add((info.st_dev, info.st_ino))
                    return result

                def answer(request, timeout=None):
                    if request.get_method() == "POST" and request.full_url.endswith("/math-problems"):
                        parent = (self.root / "state" / "exactory" / "math-posts" if use_default
                                  else self.receipt.parent)
                        for directory in (parent, *parent.parents):
                            info = directory.stat()
                            self.assertIn((info.st_dev, info.st_ino), synced, str(directory))
                    return self.answer(request, timeout)

                with patch.object(self.cli.os, "fsync", side_effect=sync), patch.object(
                        self.cli, "open_url_within_origin", answer):
                    self.run_cli(self.argv(receipt=not use_default))
                self.assertEqual(self.creation_count(), before + 1)

    def test_receipt_failure_after_creation_reports_id_and_prohibits_reposting(self):
        replace = self.cli.os.replace
        def fail_id_update(source, destination):
            if json.loads(Path(source).read_text()).get("public_id"):
                raise OSError("storage failed after creation")
            return replace(source, destination)
        with patch.object(self.cli.os, "replace", side_effect=fail_id_update):
            _, err = self.run_cli(self.argv(), 1)
        self.assertIn(PUBLIC_ID, err)
        self.assertIn("Do not post", err)
        self.assertIn("verify-problem", err)
        self.assertEqual(self.creation_count(), 1)

    def test_first_id_write_failure_advertises_durable_get_only_binding(self):
        self.receipt = self.root / "receipt with spaces.json"
        replace = self.cli.os.replace

        def fail_id_update(source, destination):
            if json.loads(Path(source).read_text()).get("public_id"):
                raise OSError("ID storage failed")
            return replace(source, destination)

        with patch.object(self.cli.os, "replace", side_effect=fail_id_update):
            _, err = self.run_cli(self.argv(), 1)
        saved = json.loads(self.receipt.read_text())
        self.assertIsNone(saved["public_id"])
        self.assertEqual(saved["submission_state"], "outcome_unknown")
        command = ("exactory verify-problem " + PUBLIC_ID + " --receipt-file " +
                   shlex.quote(str(self.receipt)) + " --bind-public-id")
        self.assertIn(command, err)
        start = len(self.sent)
        self.retry(1)
        self.assertEqual(len(self.sent), start)
        argv = shlex.split(command)[1:]
        with patch.object(self.cli.os, "replace", side_effect=OSError("binding storage failed")):
            _, err = self.run_cli(argv, 1)
        self.assertIn("binding storage failed", err)
        self.assertEqual(json.loads(self.receipt.read_text()), saved)
        self.assertEqual(len(self.sent), start)

        events = []
        fsync = self.cli.os.fsync

        def sync(descriptor):
            events.append("directory" if stat.S_ISDIR(os.fstat(descriptor).st_mode) else "file")
            return fsync(descriptor)

        def answer(request, timeout=None):
            self.assertEqual(request.get_method(), "GET")
            bound = json.loads(self.receipt.read_text())
            self.assertEqual(bound["public_id"], PUBLIC_ID)
            self.assertEqual(bound["submission_state"], "created")
            self.assertIsNone(bound["creation_response"])
            self.assertEqual(events[-2:], ["file", "directory"])
            return self.answer(request, timeout)

        with patch.object(self.cli.os, "fsync", side_effect=sync), patch.object(
                self.cli, "open_url_within_origin", answer):
            self.run_cli(argv)
        self.assertEqual(json.loads(self.receipt.read_text())["verification"]["status"], "verified")
        start = len(self.sent)
        self.run_cli(argv, 1)
        self.retry(1, "another-id")
        self.assertEqual(len(self.sent), start)
        self.retry()
        self.assertEqual(self.creation_count(), 1)

    def test_public_id_binding_rejects_ineligible_or_invalid_receipts_without_requests(self):
        self.run_cli(self.argv())
        original = json.loads(self.receipt.read_text())
        mutations = [{"public_id": PUBLIC_ID, "submission_state": "created"},
                     {"public_id": "another-id", "submission_state": "outcome_unknown"},
                     {"public_id": None, "submission_state": "created"},
                     {"public_id": None, "submission_state": "rejected"},
                     {"public_id": None, "submission_state": "outcome_unknown", "origin": "https://elsewhere.test"},
                     {"public_id": None, "submission_state": "outcome_unknown", "payload_sha256": "wrong"},
                     {"public_id": None, "submission_state": "outcome_unknown", "renderer": {}}]
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                saved = dict(original, **mutation)
                self.receipt.write_text(json.dumps(saved))
                start = len(self.sent)
                _, err = self.run_cli(["verify-problem", PUBLIC_ID, "--receipt-file", str(self.receipt),
                                       "--bind-public-id"], 1)
                self.assertIn("No request was sent", err)
                self.assertEqual(len(self.sent), start)
                self.assertEqual(json.loads(self.receipt.read_text()), saved)

    def test_public_id_binding_rejects_unroutable_ids_before_changing_receipt(self):
        self.run_cli(self.argv())
        saved = json.loads(self.receipt.read_text())
        saved.update(public_id=None, submission_state="outcome_unknown", creation_response=None)
        self.receipt.write_text(json.dumps(saved))
        for public_id in ("", ".", "..", " \t", "\ud800"):
            with self.subTest(public_id=repr(public_id)):
                self.receipt.write_text(json.dumps(saved))
                start = len(self.sent)
                self.run_cli(["verify-problem", public_id, "--receipt-file", str(self.receipt),
                              "--bind-public-id"], 1)
                self.assertEqual(len(self.sent), start)
                self.assertEqual(json.loads(self.receipt.read_text()), saved)

    def test_defensive_field_failure_is_saved_with_default_receipt_and_retry_advice(self):
        out, err = self.run_cli(self.argv("--changes-if-resolved", "x" * 100, receipt=False), 4)
        self.assertEqual(json.loads(out), self.creation)
        self.assertIn(self.cli._CHANGES_IF_RESOLVED_UNSTORED_ERR_MSG, err)
        receipts = list((self.root / "state" / "exactory" / "math-posts").glob("*.json"))
        self.assertEqual(len(receipts), 1)
        self.receipt = receipts[0]
        saved = json.loads(self.receipt.read_text())
        self.assertEqual(saved["public_id"], PUBLIC_ID)
        self.assertEqual(saved["verification"]["status"], "failed")
        self.assertIn(self.cli._CHANGES_IF_RESOLVED_UNSTORED_ERR_MSG, saved["verification"]["errors"])
        command = "exactory verify-problem " + PUBLIC_ID + " --receipt-file " + shlex.quote(str(self.receipt))
        self.assertIn(command, err)
        self.assertIn("Do not post", err)
        self.assertTrue(all(request.get_method() == "POST" for request in self.sent))
        self.retry()
        self.assertEqual(self.creation_count(), 1)

    def test_receipt_is_durable_before_stdout_even_when_output_pipe_breaks(self):
        args = self.cli._build_parser().parse_args(self.argv())
        self.cli._API_BASE_URL = self.cli._read_checked_api_base_url()
        def broken_output(answer):
            saved = json.loads(self.receipt.read_text())
            self.assertEqual(saved["public_id"], PUBLIC_ID)
            self.assertEqual(saved["creation_response"], self.creation)
            raise BrokenPipeError("closed")
        with patch.object(self.cli, "_print_json", side_effect=broken_output):
            with self.assertRaises(BrokenPipeError):
                args.handler(args)
        self.retry()
        self.assertEqual(self.creation_count(), 1)

    def test_only_exact_preflight_post_skips_public_write_gate(self):
        with patch("research_harness.automatic_overrides.check_public_write") as gate:
            self.run_cli(self.argv())
        self.assertEqual(gate.call_count, 1)
        self.assertEqual(gate.call_args.args, ("post",))
        self.assertEqual(gate.call_args.kwargs["public_action"], "POST /api/v1/math-problems")

    def test_preflight_post_redirect_is_refused_by_real_same_origin_transport(self):
        from research_harness.same_origin import SameOriginRedirectHandler
        def redirect(request, timeout=None):
            self.sent.append(request)
            return SameOriginRedirectHandler().redirect_request(
                request, io.BytesIO(), 302, "redirect", {}, "https://api.test/redirect")
        with patch.object(self.cli, "open_url_within_origin", redirect):
            _, err = self.run_cli(self.argv(), 1)
        self.assertIn("does not follow a redirect of a POST", err)
        self.assertEqual(self.creation_count(), 0)

    def test_nested_fields_cannot_share_one_rendered_formula(self):
        argv = self.argv(expression="x")
        argv[argv.index("--statement") + 1] = "s" * 60 + "$x$\n---\n$x$"
        def nested(page):
            start = page.index('<section data-math-field="statement">')
            end = page.index('</section>', start) + len('</section>')
            return (page[:start] + '<section data-math-field="statement">' +
                    page[end:].replace('</section>', '</section></section>', 1))
        self.html_change = nested
        self.run_cli(argv, 1)

    def test_tex_annotation_without_rendered_presentation_is_unverifiable(self):
        self.html_change = lambda page: page.replace(
            '<span class="katex-html" aria-hidden="true">rendered</span>', '')
        self.run_cli(self.argv(), 1)

    def test_visually_present_aria_hidden_error_is_reported(self):
        self.html_change = lambda page: page + '<span class="katex-error" aria-hidden="true" title="bad">x</span>'
        _, err = self.run_cli(self.argv(), 1)
        self.assertIn("katex-error expression x; diagnostic bad", err)

    def test_empty_or_css_hidden_presentation_is_unverifiable(self):
        self.run_cli(self.argv())
        for presentation in ('<span class="katex-html" aria-hidden="true"></span>',
                             '<span class="katex-html" aria-hidden="true"><span></span></span>',
                             '<span class="katex-html" aria-hidden="true"><span><b hidden>x</b></span></span>',
                             '<span class="katex-html" style="display:none">x</span>'):
            self.html_change = lambda page: page.replace(
                '<span class="katex-html" aria-hidden="true">rendered</span>', presentation)
            self.retry(1)

    def test_css_hidden_identity_field_and_formula_ancestors_are_unverifiable(self):
        self.run_cli(self.argv())
        attributes = ['style="opacity:0"', 'style="opacity: 0.0 !important"',
                      'style="color:red; opacity:0.000;"', 'style="opacity:.0"',
                      'style="opacity:0%"', 'style="opacity:-0.00e+2%"']
        attributes += ['class="' + name + '"' for name in
                       ("hidden", "sr-only", "visually-hidden", "invisible", "d-none", "display-none", "opacity-0")]
        targets = ('<main ', '<section data-math-field="motivation"', '<span class="katex-display"')
        for attribute in attributes:
            for target in targets:
                with self.subTest(attribute=attribute, target=target):
                    self.html_change = lambda page: ('<div ' + attribute + '>' + page + '</div>'
                        if target == '<main ' else page_with_attribute(page, target, attribute))
                    self.retry(1)
                    self.assertEqual(json.loads(self.receipt.read_text())["verification"]["status"], "failed")
        self.assertEqual(self.creation_count(), 1)

    def test_nonzero_opacity_and_unrelated_classes_remain_visible(self):
        self.run_cli(self.argv())
        for opacity in ("0.5", "0.01", ".25", "1", "0.5%", ".1%", "0.5e-1"):
            with self.subTest(opacity=opacity):
                self.html_change = lambda page: page.replace(
                    '<main ', '<main class="not-hidden invisible-label" style="opacity:' + opacity + '" ', 1)
                self.retry()

    def assert_retry_css_unverified(self, *expected_substrings):
        _, err = self.retry()
        verification = json.loads(self.receipt.read_text())["verification"]
        self.assertEqual(verification["status"], "verified")
        self.assertEqual(verification["scope"], "submitted-content-and-ssr-html")
        self.assertEqual(verification["css_visibility"], "unverified_offline")
        warnings = "\n".join(verification["css_warnings"])
        self.assertIn("computed CSS visibility cannot be verified offline", warnings)
        self.assertIn("computed CSS visibility cannot be verified offline", err)
        for substring in expected_substrings:
            self.assertIn(substring, warnings)
            self.assertIn(substring, err)

    def test_stylesheet_hiding_rules_are_reported_as_unverifiable(self):
        self.run_cli(self.argv())
        for target in ('<main ', '<section data-math-field="motivation"', '<span class="katex-display"'):
            for rule in ("display: none", "visibility: hidden", "opacity: 0", "opacity: 0.00 !important",
                         "opacity:.0", "opacity:0%", "opacity:-0.00e+2%"):
                with self.subTest(target=target, rule=rule):
                    self.html_change = lambda page: ('<style>.concealed {' + rule + '}</style>' +
                        page_with_attribute(page, target, 'class="concealed"'))
                    self.assert_retry_css_unverified()

    def test_unresolved_inline_visibility_on_required_ancestors_fails_closed(self):
        self.run_cli(self.argv())
        declarations = ("opacity:calc(0)", "opacity:var(--alpha)", "display:var(--display)",
                        "visibility:var(--visibility)", "clip-path:inset(calc(100%))",
                        "transform:scale(var(--scale))", "font-size:calc(0px)",
                        "font-size:0", "transform:scale(0)", "filter:opacity(0)")
        for declaration in declarations:
            for target in ('<main ', '<section data-math-field="motivation"', '<span class="katex-display"'):
                with self.subTest(declaration=declaration, target=target):
                    attribute = 'style="' + declaration + '"'
                    self.html_change = lambda page: ('<div ' + attribute + '>' + page + '</div>'
                        if target == '<main ' else page_with_attribute(page, target, attribute))
                    self.assert_retry_css_unverified()
        self.assertEqual(self.creation_count(), 1)

    def test_explicit_inline_hide_on_descendant_inside_katex_fails_closed(self):
        self.run_cli(self.argv())
        for declaration in ("display:none", "visibility:hidden", "visibility:collapse",
                            "content-visibility:hidden", "opacity:0"):
            with self.subTest(declaration=declaration):
                self.html_change = lambda page: page.replace(
                    '<span class="katex-html" aria-hidden="true">rendered</span>',
                    '<span class="katex-html" aria-hidden="true">visible<span style="' + declaration + '">x</span></span>')
                _, err = self.retry(1)
                self.assertIn("explicit inline hiding CSS", err)
                self.assertIn("computed CSS visibility cannot be verified offline", err)
                verification = json.loads(self.receipt.read_text())["verification"]
                self.assertEqual(verification["status"], "failed")
                self.assertEqual(verification["css_visibility"], "unverified_offline")
                self.assertTrue(verification["css_warnings"])

    def test_stylesheet_custom_properties_cannot_hide_required_ancestors(self):
        self.run_cli(self.argv())
        for target in ('<main ', '<section data-math-field="motivation"', '<span class="katex-display"'):
            with self.subTest(target=target):
                self.html_change = lambda page: ('<head><style>:root{--alpha:0}'
                    '.concealed{opacity:var(--alpha)}</style></head>' +
                    page_with_attribute(page, target, 'class="concealed"'))
                self.assert_retry_css_unverified()

    def test_unsupported_declarations_cannot_bypass_visibility_contract(self):
        self.run_cli(self.argv())
        for declaration in ("font:0px serif", "color:transparent", "width:var(--width)",
                            "overflow:hidden", "-webkit-text-fill-color:transparent"):
            for embedded in (False, True):
                with self.subTest(declaration=declaration, embedded=embedded):
                    self.html_change = lambda page: ('<style>main{' + declaration + '}</style>' + page
                        if embedded else page_with_attribute(page, '<main ', 'style="' + declaration + '"'))
                    self.assert_retry_css_unverified()

    def test_layout_and_paint_css_on_required_scopes_is_unverifiable(self):
        self.run_cli(self.argv())
        declarations = (
            "position:relative;left:-100000px", "position:relative", "position:absolute",
            "position:fixed", "position:sticky",
            "left:-100000px", "right:100000px", "top:-100000px", "bottom:100000px",
            "inset:-100000px", "inset-inline-start:-100000px", "inset-block-end:100000px",
            "margin:-100000px", "margin:0 -100000px", "margin-left:-100000px",
            "margin-right:-100000px", "margin-top:-100000px", "margin-bottom:-100000px",
            "margin-inline:-100000px", "margin-block-start:-100000px", "text-indent:-9999px",
            "z-index:-1", "float:right", "transform:translateX(-100000px)", "transform:none",
            "translate:-100000px", "translate:none", "scale:0", "scale:none", "filter:opacity(0)",
            "filter:none", "mix-blend-mode:difference", "mask:none",
            "mask-image:linear-gradient(transparent,transparent)", "clip:auto", "clip-path:inset(100%)",
            "overflow:hidden;width:0;height:0", "overflow:hidden;width:.001px;height:.001px",
            "width:0", "width:.001px", "height:0", "height:.001px", "max-width:0",
            "max-width:.001px", "max-height:0", "max-height:.001px", "line-height:0",
            "letter-spacing:-9999px", "color:#fff;background-color:#fff", "color:#fff",
            "background:#fff", "background-color:#fff", "background-image:linear-gradient(white,white)",
            "text-fill-color:transparent", "-webkit-text-fill-color:transparent", "fill:white", "stroke:white",
        )
        targets = ('<main ', '<section data-math-field="motivation"', '<span class="katex-display"')
        for declaration in declarations:
            for target in targets:
                for ancestor in (False, True):
                    for embedded in (False, True):
                        with self.subTest(declaration=declaration, target=target,
                                          ancestor=ancestor, embedded=embedded):
                            def changed(page):
                                attribute = ('class="concealed"' if embedded else
                                             'style="' + declaration + '"')
                                if ancestor:
                                    start = page.index(target)
                                    end = (len(page) if target == '<main ' else
                                           page.index('</section>', start) +
                                           (len('</section>') if target.startswith('<section') else 0))
                                    page = (page[:start] + '<div ' + attribute + '>' + page[start:end] +
                                            '</div>' + page[end:])
                                else:
                                    page = page_with_attribute(page, target, attribute)
                                return ('<head><style>.concealed{' + declaration + '}</style></head>' + page
                                        if embedded else page)

                            self.html_change = changed
                            self.assert_retry_css_unverified()
        self.assertEqual(self.creation_count(), 1)

    def test_katex_strut_layout_cannot_exempt_content_or_embedded_css(self):
        self.run_cli(self.argv())
        for replacement in (
                '<span class="strut" style="height:.001em;vertical-align:-9999em">rendered</span>',
                '<span class="strut" style="height:1.2em;vertical-align:-0.25em"><b>rendered</b></span>',
                '<span class="strut" style="height:1.2em;vertical-align:-0.25em">rendered</span>',
                '<span class="strut" style="height:100000em"></span>rendered',
                '<span class="strut" style="height:1.2em;vertical-align:-9999em"></span>rendered',
                '<span class="strut" style="height:1.2em;vertical-align:1em"></span>rendered',
                '<span class="strut" style="height:1.2em;vertical-align:-+0.25em"></span>rendered',
                '<span class="strut" style="height:1.2em;height:1em"></span>rendered',
                '<span class="strut" style="vertical-align:-0.25em"></span>rendered',
                '<span class="strut" style="height:1.2em;left:-100000px"></span>rendered',
                '<span class="strut" style="height:0"></span>rendered'):
            with self.subTest(replacement=replacement):
                self.html_change = lambda page: page.replace('>rendered</span>', '>' + replacement + '</span>')
                self.assert_retry_css_unverified()
        self.html_change = lambda page: ('<head><style>.strut{height:1.2em;vertical-align:-0.25em}</style></head>' +
            page.replace('>rendered</span>', '><span class="strut"></span>rendered</span>'))
        self.assert_retry_css_unverified()

    def test_inactive_styles_and_stylesheet_links_do_not_affect_verification(self):
        self.run_cli(self.argv())
        for tag in ("template", "noscript", "script", "textarea", "title"):
            with self.subTest(tag=tag):
                self.html_change = lambda page: ('<' + tag + '><style>main{opacity:0}</style>'
                    '<link rel="stylesheet" href="/inactive.css"></' + tag + '>' + page)
                self.retry()
                verification = json.loads(self.receipt.read_text())["verification"]
                self.assertEqual(verification["css_visibility"], "verified_offline")
                self.assertEqual(verification["css_warnings"], [])

    def test_active_linked_stylesheets_require_offline_resolution(self):
        self.run_cli(self.argv())
        for href in ("/fake.css", "/_next/static/css/app.css", "https://example.org/katex.min.css"):
            with self.subTest(href=href):
                self.html_change = lambda page: ('<head><link rel="alternate StyleSheet" href="' + href +
                    '"></head>' + page)
                self.assert_retry_css_unverified("linked stylesheet")

    def test_resolved_literal_css_and_katex_layout_pass_offline_contract(self):
        # Linked Next.js/Tailwind sheets need resolution. Names and URLs do not establish their contents.
        self.html_change = lambda page: ('<head><link rel="preload" as="style" href="/unused.css">'
            '<style>.flex{display:flex}.text-xl{font-size:1.25rem}.katex{opacity:1}</style></head>' +
            page.replace('<main ', '<main class="flex text-xl" style="visibility:visible;position:static" ', 1).replace(
                'aria-hidden="true">rendered', 'aria-hidden="true"><span class="base">'
                '<span class="katex-strut" style="height:1.2em;vertical-align:-0.25em"></span>'
                '<span class="mord mathnormal" style="font-size:1.21em">x</span></span>'))
        self.run_cli(self.argv())

    def test_nested_fields_do_not_supply_text_to_empty_outer_fields(self):
        argv = self.argv()
        argv[argv.index("--statement") + 1] = "s" * 60

        def nested(page):
            start = page.index('<section data-math-field="statement">')
            return (page[:start] + '<section data-math-field="statement">'
                    '<section data-math-field="motivation"><section data-math-field="currentState">'
                    '<section data-math-field="resolutionCriteria">Only the innermost field has text.'
                    '</section></section></section></section></main>')

        self.html_change = nested
        _, err = self.run_cli(argv, 1)
        for field in ("statement", "motivation", "currentState"):
            self.assertIn(field + ": the nonempty submitted field has no visible content.", err)
        self.assertEqual(json.loads(self.receipt.read_text())["verification"]["status"], "failed")

    def test_nonempty_fields_require_visible_content_inside_their_containers(self):
        self.run_cli(self.argv())
        for field in ("statement", "motivation", "currentState", "resolutionCriteria"):
            for content in ("", " \n\t", "\u200b\u2060", '<span hidden>hidden text</span>',
                            '<script>script text</script>', '<style>.example {color:red}</style>'):
                with self.subTest(field=field, content=content):
                    self.html_change = lambda page: re.sub(
                        r'(<section data-math-field="' + field + r'">).*?(</section>)',
                        lambda match: match.group(1) + content + match.group(2), page, flags=re.S)
                    _, err = self.retry(1)
                    self.assertIn(field, err)
                    self.assertIn("visible content", err)

    def test_empty_plain_text_hydration_shell_is_unverifiable(self):
        argv = self.argv()
        argv[argv.index("--statement") + 1] = "s" * 60
        self.html_change = lambda page: re.sub(r'(<section data-math-field="[^"]+">).*?(</section>)',
            lambda match: match.group(1) + match.group(2), page, flags=re.S)
        _, err = self.run_cli(argv, 1)
        for field in ("statement", "motivation", "currentState", "resolutionCriteria"):
            self.assertIn(field + ":", err)
        self.assertEqual(json.loads(self.receipt.read_text())["verification"]["status"], "failed")

    def test_sibling_fields_with_identical_formulas_are_verified_independently(self):
        argv = self.argv(expression="x")
        argv[argv.index("--statement") + 1] = "s" * 60 + "$x$\n---\n$x$"
        self.run_cli(argv)

    def test_unsupported_absent_sixth_field_is_not_a_successful_historical_comparison(self):
        self.run_cli(self.argv())
        verification = json.loads(self.receipt.read_text())["verification"]
        comparison = verification["comparisons"]["changesIfResolved"]
        self.assertIsNone(comparison["equal"])
        self.assertEqual(comparison["status"], "unsupported")
        self.assertEqual(verification["scope"], "submitted-content-and-ssr-html")
        self.assertEqual(verification["css_visibility"], "verified_offline")
        self.assertEqual(verification["css_warnings"], [])
        self.assertEqual(verification["historical_comparison"], "incomplete")

    def test_supported_null_sixth_field_is_a_complete_presence_comparison(self):
        def supported(report):
            report["math_fields"].append("changesIfResolved")
            report["fields"]["changesIfResolved"] = {"present": False, "formulas": []}
            return report
        self.report_change = supported
        self.detail_change = lambda detail: dict(detail, changesIfResolved=None)
        self.run_cli(self.argv())
        verification = json.loads(self.receipt.read_text())["verification"]
        self.assertTrue(verification["comparisons"]["changesIfResolved"]["equal"])
        self.assertEqual(verification["historical_comparison"], "complete")

    def test_malformed_receipt_payload_is_refused_without_requests(self):
        self.run_cli(self.argv())
        saved = json.loads(self.receipt.read_text())
        saved["payload"] = []
        saved["payload_sha256"] = self.cli._math_payload_digest([])
        self.receipt.write_text(json.dumps(saved))
        count = len(self.sent)
        self.retry(1)
        self.assertEqual(len(self.sent), count)

    def test_uncertain_creation_is_retained_and_never_retried_automatically(self):
        original = self.answer
        def lost_answer(request, timeout=None):
            if request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path == "/api/v1/math-problems":
                self.sent.append(request)
                raise urllib.error.URLError("connection reset after send")
            return original(request, timeout)
        with patch.object(self.cli, "open_url_within_origin", lost_answer):
            _, err = self.run_cli(self.argv(), 1)
        self.assertIn("uncertain", err)
        saved = json.loads(self.receipt.read_text())
        self.assertEqual(saved["submission_state"], "outcome_unknown")
        self.assertIsNone(saved["public_id"])
        self.assertEqual(self.creation_count(), 1)
        count = len(self.sent)
        self.retry(1)
        self.assertEqual(len(self.sent), count)

    def test_timeout_incomplete_non_json_and_server_error_keep_uncertain_receipt(self):
        class IncompleteResponse(_FakeResponse):
            def read(self):
                raise http.client.IncompleteRead(b'{"id":', 30)
        original = self.answer
        for failure in ("timeout", "incomplete", "non-json", "503"):
            with self.subTest(failure=failure):
                self.sent.clear()
                self.receipt = self.root / (failure + '.json')
                def lost_answer(request, timeout=None):
                    if request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path == "/api/v1/math-problems":
                        self.sent.append(request)
                        if failure == "timeout":
                            raise TimeoutError("creation answer timed out")
                        if failure == "incomplete":
                            return IncompleteResponse(b'', 201)
                        if failure == "503":
                            raise urllib.error.HTTPError(request.full_url, 503, "unavailable", {}, io.BytesIO(b'{}'))
                        return _FakeResponse(b'not JSON', 201)
                    return original(request, timeout)
                with patch.object(self.cli, "open_url_within_origin", lost_answer):
                    self.run_cli(self.argv(), 1)
                self.assertEqual(json.loads(self.receipt.read_text())["submission_state"], "outcome_unknown")
                self.assertEqual(self.creation_count(), 1)
                self.assertTrue(all(request.get_method() == "POST" for request in self.sent))
                count = len(self.sent)
                self.retry(1)
                self.assertEqual(len(self.sent), count)

    def test_nonfinite_creation_response_cannot_prevent_first_id_retention(self):
        original = self.answer
        for number in ("1e999", "NaN", "Infinity"):
            with self.subTest(number=number):
                self.sent.clear()
                self.receipt = self.root / (number + '.json')
                def nonfinite(request, timeout=None):
                    if request.get_method() == "POST" and urllib.parse.urlsplit(request.full_url).path == "/api/v1/math-problems":
                        self.sent.append(request)
                        return _FakeResponse(('{"id":"' + PUBLIC_ID + '","extra":' + number + '}').encode(), 201)
                    return original(request, timeout)
                with patch.object(self.cli, "open_url_within_origin", nonfinite):
                    out, err = self.run_cli(self.argv(), 1)
                self.assertEqual(json.loads(out)["id"], PUBLIC_ID)
                self.assertEqual(json.loads(self.receipt.read_text())["public_id"], PUBLIC_ID)
                self.assertIn("Do not post", err)
                self.assertEqual(self.creation_count(), 1)
                self.retry()

    def test_file_and_directory_are_synced_before_creation_id_is_printed(self):
        events = []
        fsync = self.cli.os.fsync
        print_json = self.cli._print_json
        def synced(descriptor):
            events.append("directory" if stat.S_ISDIR(os.fstat(descriptor).st_mode) else "file")
            return fsync(descriptor)
        def printed(answer):
            self.assertEqual(events[-2:], ["file", "directory"])
            self.assertEqual(json.loads(self.receipt.read_text())["public_id"], PUBLIC_ID)
            return print_json(answer)
        with patch.object(self.cli.os, "fsync", side_effect=synced), patch.object(self.cli, "_print_json", side_effect=printed):
            self.run_cli(self.argv())
        self.assertEqual(self.receipt.stat().st_mode & 0o777, 0o600)

    def test_neighboring_routes_and_methods_still_use_public_write_gate(self):
        self.cli._API_BASE_URL = "https://api.test"
        for method, path in (("PUT", "/api/v1/math-problems/preflight"),
                             ("POST", "/api/v1/math-problems/preflight/"),
                             ("POST", "/api/v1/math-problems/preflight?probe=1"),
                             ("POST", "/api/v1/math-problems")):
            with self.subTest(method=method, path=path):
                with patch("research_harness.automatic_overrides.check_public_write", side_effect=RuntimeError("gate applied")):
                    with self.assertRaisesRegex(RuntimeError, "gate applied"):
                        self.cli._send_request(method, path, {})


class TestMathPageKatexCompatibility(unittest.TestCase):
    def setUp(self):
        self.cli = _load_cli()

    def page_for(self, tex="x", display=True):
        delimiter = "$$" if display else "$"
        body = {"title": "KaTeX compatibility", "statement": delimiter + tex + delimiter}
        receipt = {"payload": body, "renderer": RENDERER, "preflight": preflight_report(body)}
        page = (f'<main data-math-problem-id="{PUBLIC_ID}" '
                f'data-math-renderer="{html.escape(json.dumps(RENDERER), quote=True)}">'
                f'<h1>{body["title"]}</h1><section data-math-field="statement">' +
                KATEX_0184_HTML[tex, display] + '</section></main>')
        return page, receipt

    def assert_css_rejected(self, page, receipt, *, expect_error=False):
        errors, css_warnings = self.cli._check_math_page(page, PUBLIC_ID, receipt)
        if expect_error:
            self.assertTrue(errors, (errors, css_warnings))
        self.assertTrue(any("computed CSS visibility cannot be verified offline" in warning for warning in css_warnings),
                        (errors, css_warnings))

    def wrap_target(self, page, target, attribute):
        start = page.index(target)
        tag = re.match(r"<([a-z]+)", target).group(1)
        depth = 0
        for match in re.finditer(r"</?" + tag + r"\b[^>]*>", page[start:]):
            depth += -1 if match.group().startswith("</") else 1
            if depth == 0:
                end = start + match.end()
                return page[:start] + '<span ' + attribute + '>' + page[start:end] + '</span>' + page[end:]
        self.fail("The controlled fixture has no closing tag for " + target)

    def test_real_katex_0184_inline_and_display_output_is_verified(self):
        for tex, display in KATEX_0184_HTML:
            with self.subTest(tex=tex, display=display):
                page, receipt = self.page_for(tex, display)
                self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))

    def test_twelve_positioning_and_color_masking_controls_still_fail_closed(self):
        page, receipt = self.page_for()
        self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))
        for declaration in ("position:relative;left:-100000px", "color:#fff;background-color:#fff"):
            for target in ('<main ', '<section data-math-field="statement"', '<span class="katex-display"'):
                for embedded in (False, True):
                    with self.subTest(declaration=declaration, target=target, embedded=embedded):
                        # Put the attack on an ancestor, not on the protected container itself.
                        attribute = ('class="concealed"' if embedded else 'style="' + declaration + '"')
                        changed = self.wrap_target(page, target, attribute)
                        if embedded:
                            changed = '<style>.concealed{' + declaration + '}</style>' + changed
                        self.assert_css_rejected(changed, receipt)

    def test_hiding_css_inside_real_katex_layout_still_fails_closed(self):
        page, receipt = self.page_for("x^2")
        self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))
        declarations = (
            "display:none", "visibility:hidden", "visibility:collapse", "content-visibility:hidden",
            "opacity:0", "opacity:.5", "opacity:99%", "opacity:NaN", "opacity:infinity", "opacity:inherit",
            "opacity:calc(1)", "opacity:var(--alpha)", "color:transparent", "color:#fff;background:#fff",
            "background-color:white", "-webkit-text-fill-color:transparent", "fill:transparent",
            "position:fixed;top:-100000px", "position:absolute;left:-100000px",
            "position:relative;left:-100000px", "left:-100000px", "right:-100000px", "top:-100000px",
            "height:calc(1em)", "width:var(--width)", "clip:rect(0,0,0,0)", "clip-path:inset(100%)",
            "transform:scale(0)", "filter:opacity(0)", "overflow:hidden", "height:100000em",
            "top:-11em", "margin-left:-101px", "width:101%", "height:1e999em", "width:NaNem",
            "height:-1em", "min-width:-1px", "border-bottom-width:-1em", "padding-left:-1em",
            "top:-+1em", "height:1em;height:2em",
        )
        for declaration in declarations:
            explicit_hide = declaration in (
                "display:none", "visibility:hidden", "visibility:collapse",
                "content-visibility:hidden", "opacity:0",
            )
            for target in ('<span class="msupsub"', '<span class="mord mathnormal"'):
                with self.subTest(declaration=declaration, target=target):
                    changed = page_with_attribute(page, target, 'style="' + declaration + '"')
                    self.assert_css_rejected(changed, receipt, expect_error=explicit_hide)

    def test_geometry_on_unrecognized_katex_classes_is_rejected(self):
        page, receipt = self.page_for("x^2")
        self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))
        declarations = ("height:1em", "min-width:1em", "width:50%", "top:-1em", "vertical-align:-1px",
                        "margin-top:1em", "margin-right:.1em", "margin-left:-.1em", "margin-bottom:1px",
                        "padding-left:.5em", "border-bottom-width:.04em", "position:relative")
        for declaration in declarations:
            with self.subTest(declaration=declaration):
                changed = page_with_attribute(page, '<span class="msupsub"', 'style="' + declaration + '"')
                self.assert_css_rejected(changed, receipt)
                # The presentation root itself and its MathML sibling never receive the exception.
                for target in ('<span class="katex-html"', '<span class="katex-mathml"'):
                    self.assert_css_rejected(page_with_attribute(page, target, 'style="' + declaration + '"'), receipt)
                self.assert_css_rejected('<style>.msupsub{' + declaration + '}</style>' + page, receipt)

    def test_nested_inline_offsets_cannot_hide_real_katex_glyphs(self):
        page, receipt = self.page_for()
        for declaration in ("position:relative;top:-100px", "top:-2em"):
            with self.subTest(declaration=declaration):
                changed = page.replace('<span class="mord mathnormal">x</span>',
                    ('<span style="' + declaration + '">') * 20 +
                    '<span class="mord mathnormal">x</span>' + '</span>' * 20)
                self.assert_css_rejected(changed, receipt)

    def test_vlist_row_offsets_are_bounded_across_ancestors_and_reset_for_siblings(self):
        page, receipt = self.page_for()
        glyph = '<span class="mord mathnormal">x</span>'
        for offset in ("-2em", "2em"):
            with self.subTest(offset=offset):
                row = '<span class="vlist"><span style="top:' + offset + '">'
                nested = page.replace(glyph, row * 20 + glyph + '</span></span>' * 20)
                self.assert_css_rejected(nested, receipt)
                siblings = page.replace(glyph, (row + glyph + '</span></span>') * 20)
                self.assertEqual(self.cli._check_math_page(siblings, PUBLIC_ID, receipt), ([], []))

    def test_inline_geometry_requires_the_em_unit_and_direct_vlist_rows(self):
        page, receipt = self.page_for("x^2")
        for declaration in ("top:-2em", "top:-2px", "top:-2%", "left:-2px", "right:2px",
                            "bottom:2px", "position:relative", "position:static"):
            for tag, classes in (("span", ""), ("span", "svg-align"), ("b", "svg-align"),
                                 ("span", "mord mathnormal")):
                with self.subTest(declaration=declaration, tag=tag, classes=classes):
                    changed = page.replace('<span class="mord mathnormal">x</span>',
                        '<' + tag + ' class="' + classes + '" style="' + declaration + '">x</' + tag + '>')
                    self.assert_css_rejected(changed, receipt)
        for value in ("-2px", "-2%"):
            with self.subTest(row_top=value):
                self.assert_css_rejected(page.replace('top:-3.113em', 'top:' + value), receipt)

    def test_operator_and_delimiter_positioning_exceptions_only_allow_zero_top(self):
        for tex in (r"\sum_{k=1}^{n} \sqrt{a_k}", r"\binom{n}{k}"):
            page, receipt = self.page_for(tex, False)
            for value in ("1em", "-1em", "0px"):
                with self.subTest(tex=tex, top=value):
                    self.assert_css_rejected(page.replace('top:0em', 'top:' + value), receipt)

    def test_horizontal_katex_geometry_is_bounded_across_ancestors(self):
        page, receipt = self.page_for()
        glyph = '<span class="mord mathnormal">x</span>'
        for classes, declaration in (("mord", "padding-left:2em"),
                                     ("mord mathnormal", "margin-right:2em"),
                                     ("mord mathnormal", "margin-right:-2em")):
            with self.subTest(classes=classes, declaration=declaration):
                wrapper = '<span class="' + classes + '" style="' + declaration + '">'
                self.assert_css_rejected(page.replace(glyph, wrapper * 20 + glyph + '</span>' * 20), receipt)

    def test_padding_and_trailing_margin_cannot_cancel(self):
        page, receipt = self.page_for()
        glyph = '<span class="mord mathnormal">x</span>'
        pair = ('<span class="mord" style="padding-left:10em">'
                '<span class="mord mathnormal" style="margin-right:-10em">')
        for count in (1, 20):
            with self.subTest(pairs=count):
                changed = page.replace(glyph, pair * count + glyph + '</span></span>' * count)
                self.assert_css_rejected(changed, receipt)

    def test_alternating_vertical_offsets_cannot_cancel(self):
        page, receipt = self.page_for()
        glyph = '<span class="mord mathnormal">x</span>'
        pair = ('<span class="vlist"><span style="top:2em">'
                '<span class="vlist"><span style="top:-2em">')
        changed = page.replace(glyph, pair * 10 + glyph + '</span></span>' * 20)
        self.assert_css_rejected(changed, receipt)

    def test_each_horizontal_offset_has_a_monotone_bound_and_resets_for_siblings(self):
        page, receipt = self.page_for()
        glyph = '<span class="mord mathnormal">x</span>'
        layouts = (("padding-left", '<span class="mord" style="', '</span>'),
                   ("margin-left", '<span class="vlist"><span style="', '</span></span>'),
                   ("margin-right", '<span class="mord mathnormal" style="', '</span>'))
        for name, opening, closing in layouts:
            signs = (1,) if name == "padding-left" else (1, -1)
            for sign in signs:
                with self.subTest(property=name, sign=sign):
                    wrapper = opening + name + ':' + str(sign * .25) + 'em">'
                    siblings = page.replace(glyph, (wrapper + glyph + closing) * 20)
                    self.assertEqual(self.cli._check_math_page(siblings, PUBLIC_ID, receipt), ([], []))
                    nested = page.replace(glyph, wrapper * 20 + glyph + closing * 20)
                    self.assert_css_rejected(nested, receipt)
            if name != "padding-left":
                with self.subTest(property=name, alternating=True):
                    pair = opening + name + ':0.25em">' + opening + name + ':-0.25em">'
                    changed = page.replace(glyph, pair * 10 + glyph + closing * 20)
                    self.assert_css_rejected(changed, receipt)
        pair = ('<span class="mord" style="padding-left:0.25em">'
                '<span class="mord mathnormal" style="margin-right:-0.25em">')
        self.assert_css_rejected(page.replace(glyph, pair * 20 + glyph + '</span></span>' * 20), receipt)

    def test_horizontal_declarations_are_limited_to_one_em(self):
        page, receipt = self.page_for()
        glyph = '<span class="mord mathnormal">x</span>'
        for replacement in (
                '<span class="mord" style="padding-left:1.01em">' + glyph + '</span>',
                '<span class="vlist"><span style="margin-left:1.01em">' + glyph + '</span></span>',
                '<span class="vlist"><span style="margin-left:-1.01em">' + glyph + '</span></span>',
                '<span class="mord mathnormal" style="margin-right:1.01em">x</span>',
                '<span class="mord mathnormal" style="margin-right:-1.01em">x</span>'):
            with self.subTest(replacement=replacement):
                self.assert_css_rejected(page.replace(glyph, replacement), receipt)

    def test_real_radical_svg_requires_positive_inline_and_attribute_dimensions(self):
        page, receipt = self.page_for(r"\sum_{k=1}^{n} \sqrt{a_k}")
        for declaration in ("width:0px;height:0px", "width:0", "height:0", "width:0px", "height:0em"):
            with self.subTest(style=declaration):
                self.assert_css_rejected(page.replace('<svg ', '<svg style="' + declaration + '" ', 1), receipt)
        for name, original in (("width", "400em"), ("height", "1.08em")):
            for value in ("0", "0px", "0em", "-1em", "NaN", "1e999em"):
                with self.subTest(attribute=name, value=value):
                    self.assert_css_rejected(page.replace(name + '="' + original + '"',
                                                         name + '="' + value + '"'), receipt)

    def test_content_cannot_claim_a_strut_opacity_exception(self):
        page, receipt = self.page_for()
        self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))
        for name in ("strut", "katex-strut"):
            with self.subTest(name=name):
                changed = page.replace('class="mord mathnormal"', 'class="' + name + '" style="opacity:.5"')
                self.assert_css_rejected(changed, receipt)

    def test_internal_svg_descendants_cannot_reduce_opacity(self):
        page, receipt = self.page_for(r"\sum_{k=1}^{n} \sqrt{a_k}")
        self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))
        for target in ("<svg ", "<path "):
            with self.subTest(target=target):
                self.assert_css_rejected(page_with_attribute(page, target, 'style="opacity:.5"'), receipt)

    def test_required_containers_and_all_ancestors_stay_strict_even_inside_katex_html(self):
        page, receipt = self.page_for()
        page = '<span class="katex-html">' + page + '</span>'
        self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))
        targets = ('<main ', '<section data-math-field="statement"', '<span class="katex-display"',
                   '<span class="katex"')
        for target in targets:
            for ancestor in (False, True):
                for declaration in ("height:1em", "top:-1em", "margin-right:.1em", "position:relative"):
                    with self.subTest(target=target, ancestor=ancestor, declaration=declaration):
                        attribute = 'style="' + declaration + '"'
                        if ancestor:
                            changed = self.wrap_target(page, target, attribute)
                        else:
                            changed = page_with_attribute(page, target, attribute)
                        self.assert_css_rejected(changed, receipt)

    def test_real_katex_preserves_active_and_inactive_stylesheet_checks(self):
        page, receipt = self.page_for()
        self.assertEqual(self.cli._check_math_page(page, PUBLIC_ID, receipt), ([], []))
        for sheet in ('<style>.mord{top:calc(-100000px)}</style>',
                      '<style>.mord{height:var(--height)}</style>',
                      '<link rel="stylesheet" href="/katex.min.css">'):
            with self.subTest(sheet=sheet):
                self.assert_css_rejected(sheet + page, receipt)
                self.assertEqual(self.cli._check_math_page('<template>' + sheet + '</template>' + page,
                                                          PUBLIC_ID, receipt), ([], []))


if __name__ == "__main__":
    unittest.main()
