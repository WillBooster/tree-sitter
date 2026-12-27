// oxlint-disable unicorn/no-null -- These tests exercise the published API contract for null values.
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

import type { ParseState, Tree } from '../../../src';
import { Language, Parser } from '../../../src';
import { C } from '../../../src/constants';
import helper, { type LanguageName } from '../../helpers/helper';

let JavaScript: Language;
let HTML: Language;
let JSON: Language;
let Python: Language;
let languageURL: (name: LanguageName) => string;

describe('Parser', () => {
  let parser: Parser;

  beforeAll(async () => {
    ({ JavaScript, HTML, JSON, Python, languageURL } = helper);
  });

  beforeEach(() => {
    parser = new Parser();
  });

  afterEach(() => {
    parser.delete();
  });

  describe('.setLanguage', () => {
    it('allows setting the language to null', () => {
      expect(parser.language).toBeNull();
      parser.setLanguage(JavaScript);
      expect(parser.language).toBe(JavaScript);
      parser.setLanguage(null);
      expect(parser.language).toBeNull();
    });

    it('throws an exception when the given object is not a tree-sitter language', () => {
      expect(() => {
        // @ts-expect-error Testing invalid arguments
        parser.setLanguage({});
      }).toThrow(/Argument must be a Language/);
      expect(() => {
        // @ts-expect-error Testing invalid arguments
        parser.setLanguage(1);
      }).toThrow(/Argument must be a Language/);
    });
  });

  describe('.setLogger', () => {
    beforeEach(() => {
      parser.setLanguage(JavaScript);
    });

    it('calls the given callback for each parse event', () => {
      const debugMessages: string[] = [];
      parser.setLogger((message) => debugMessages.push(message));
      parser.parse('a + b + c')!;
      expect(debugMessages).toEqual(
        expect.arrayContaining([
          "skip character:' '",
          "consume character:'b'",
          expect.stringMatching(/^reduce sym:program, child_count:1, state:\d+$/),
          expect.stringMatching(/^accept state:\d+$/),
        ])
      );
    });

    it('allows the callback to be retrieved later', () => {
      const callback = vi.fn();
      parser.setLogger(callback);
      expect(parser.getLogger()).toBe(callback);
      parser.setLogger(false);
      expect(parser.getLogger()).toBeNull();
    });

    it('disables debugging when given a falsy value', () => {
      const debugMessages: string[] = [];
      parser.setLogger((message) => debugMessages.push(message));
      parser.setLogger(false);
      parser.parse('a + b * c')!;
      expect(debugMessages).toHaveLength(0);
    });

    it("throws an error when given a truthy value that isn't a function", () => {
      expect(() => {
        // @ts-expect-error Testing invalid arguments
        parser.setLogger('5');
      }).toThrow('Logger callback must be a function');
    });

    it('rethrows errors thrown by the logging callback', () => {
      const error = new Error('The error message');
      parser.setLogger(() => {
        throw error;
      });
      expect(() => parser.parse('ok;')).toThrow('The error message');
    });
  });

  describe('one included range', () => {
    it('parses the text within a range', () => {
      parser.setLanguage(HTML);
      const sourceCode = "<span>hi</span><script>console.log('sup');</script>";
      const htmlTree = parser.parse(sourceCode)!;
      const scriptContentNode = htmlTree.rootNode.child(1)!.child(1)!;
      expect(scriptContentNode.type).toBe('raw_text');

      parser.setLanguage(JavaScript);
      expect(parser.getIncludedRanges()).toEqual([
        {
          startIndex: 0,
          endIndex: 2_147_483_647,
          startPosition: { row: 0, column: 0 },
          endPosition: { row: 4_294_967_295, column: 2_147_483_647 },
        },
      ]);

      const ranges = [
        {
          startIndex: scriptContentNode.startIndex,
          endIndex: scriptContentNode.endIndex,
          startPosition: scriptContentNode.startPosition,
          endPosition: scriptContentNode.endPosition,
        },
      ];

      const jsTree = parser.parse(sourceCode, { includedRanges: ranges })!;
      expect(parser.getIncludedRanges()).toEqual(ranges);

      expect(jsTree.rootNode.toString()).toBe(
        '(program (expression_statement (call_expression ' +
          'function: (member_expression object: (identifier) property: (property_identifier)) ' +
          'arguments: (arguments (string (string_fragment))))))'
      );
      expect(jsTree.rootNode.startPosition).toEqual({ row: 0, column: sourceCode.indexOf('console') });
    });
  });

  describe('multiple included ranges', () => {
    it('parses the text within multiple ranges', () => {
      parser.setLanguage(JavaScript);
      const sourceCode = "html `<div>Hello, ${name.toUpperCase()}, it's <b>${now()}</b>.</div>`";
      const jsTree = parser.parse(sourceCode)!;
      const templateStringNode = jsTree.rootNode.descendantForIndex(
        sourceCode.indexOf('`<'),
        sourceCode.indexOf('>`')
      )!;
      expect(templateStringNode.type).toBe('template_string');

      const openQuoteNode = templateStringNode.child(0)!;
      const interpolationNode1 = templateStringNode.child(2)!;
      const interpolationNode2 = templateStringNode.child(4)!;
      const closeQuoteNode = templateStringNode.child(6)!;

      parser.setLanguage(HTML);
      const htmlRanges = [
        {
          startIndex: openQuoteNode.endIndex,
          startPosition: openQuoteNode.endPosition,
          endIndex: interpolationNode1.startIndex,
          endPosition: interpolationNode1.startPosition,
        },
        {
          startIndex: interpolationNode1.endIndex,
          startPosition: interpolationNode1.endPosition,
          endIndex: interpolationNode2.startIndex,
          endPosition: interpolationNode2.startPosition,
        },
        {
          startIndex: interpolationNode2.endIndex,
          startPosition: interpolationNode2.endPosition,
          endIndex: closeQuoteNode.startIndex,
          endPosition: closeQuoteNode.startPosition,
        },
      ];

      const htmlTree = parser.parse(sourceCode, { includedRanges: htmlRanges })!;

      expect(htmlTree.rootNode.toString()).toBe(
        '(document (element' +
          ' (start_tag (tag_name))' +
          ' (text)' +
          ' (element (start_tag (tag_name)) (end_tag (tag_name)))' +
          ' (text)' +
          ' (end_tag (tag_name))))'
      );
      expect(htmlTree.getIncludedRanges()).toEqual(htmlRanges);

      const divElementNode = htmlTree.rootNode.child(0)!;
      const helloTextNode = divElementNode.child(1)!;
      const bElementNode = divElementNode.child(2)!;
      const bStartTagNode = bElementNode.child(0)!;
      const bEndTagNode = bElementNode.child(1)!;

      expect(helloTextNode.type).toBe('text');
      expect(helloTextNode.startIndex).toBe(sourceCode.indexOf('Hello'));
      expect(helloTextNode.endIndex).toBe(sourceCode.indexOf(' <b>'));

      expect(bStartTagNode.type).toBe('start_tag');
      expect(bStartTagNode.startIndex).toBe(sourceCode.indexOf('<b>'));
      expect(bStartTagNode.endIndex).toBe(sourceCode.indexOf('${now()}'));

      expect(bEndTagNode.type).toBe('end_tag');
      expect(bEndTagNode.startIndex).toBe(sourceCode.indexOf('</b>'));
      expect(bEndTagNode.endIndex).toBe(sourceCode.indexOf('.</div>'));
    });
  });

  describe('an included range containing mismatched positions', () => {
    it('parses the text within the range', () => {
      const sourceCode = '<div>test</div>{_ignore_this_part_}';

      parser.setLanguage(HTML);

      const endIndex = sourceCode.indexOf('{_ignore_this_part_');

      const rangeToParse = {
        startIndex: 0,
        startPosition: { row: 10, column: 12 },
        endIndex,
        endPosition: { row: 10, column: 12 + endIndex },
      };

      const htmlTree = parser.parse(sourceCode, { includedRanges: [rangeToParse] })!;

      expect(htmlTree.getIncludedRanges()[0]).toEqual(rangeToParse);

      expect(htmlTree.rootNode.toString()).toBe(
        '(document (element (start_tag (tag_name)) (text) (end_tag (tag_name))))'
      );
    });
  });

  describe('.parse', () => {
    let tree: Tree | null;

    beforeEach(() => {
      tree = null;
      parser.setLanguage(JavaScript);
    });

    afterEach(() => {
      if (tree) tree.delete();
    });

    it('reads from the given input', () => {
      const parts = ['first', '_', 'second', '_', 'third'];
      tree = parser.parse(() => parts.shift())!;
      expect(tree.rootNode.toString()).toBe('(program (expression_statement (identifier)))');
    });

    it.each([undefined, 64 * 1024 * 1024])(
      'restores the Wasm stack on an uncaught nested parse with limit %s',
      (maxMemoryBytes) => {
        const before = C.stackSave();
        expect(() =>
          parser.parse(
            () => {
              parser.parse('different');
              return '';
            },
            { maxMemoryBytes }
          )
        ).toThrow('nested parse');
        expect(C.stackSave()).toBe(before);
      }
    );

    it('keeps the active input intact when a callback attempts a nested parse', () => {
      const other = new Parser().setLanguage(JavaScript);
      try {
        const source = 'let value = 42;';
        tree = parser.parse((index) => {
          if (index === 0) expect(() => other.parse('different')).toThrow('nested parse');
          return source.slice(index, index + 4);
        });
        expect(tree?.rootNode.toString()).toBe(
          '(program (lexical_declaration (variable_declarator name: (identifier) value: (number))))'
        );
        const next = other.parse('different');
        expect(next?.rootNode.text).toBe('different');
        next?.delete();
      } finally {
        other.delete();
      }
    });

    it("stops reading when the input callback returns something that's not a string", () => {
      const parts = ['abc', 'def', 'ghi', {}, {}, {}, 'second-word', ' '];
      tree = parser.parse(() => parts.shift() as string)!;
      expect(tree.rootNode.toString()).toBe('(program (expression_statement (identifier)))');
      expect(tree.rootNode.endIndex).toBe(9);
      expect(parts).toHaveLength(2);
    });

    it('throws an exception when the given input is not a function', () => {
      // @ts-expect-error Testing invalid arguments
      expect(() => parser.parse(null)).toThrow('Argument must be a string or a function');
      // @ts-expect-error Testing invalid arguments
      expect(() => parser.parse(5)).toThrow('Argument must be a string or a function');
      // @ts-expect-error Testing invalid arguments
      expect(() => parser.parse({})).toThrow('Argument must be a string or a function');
    });

    it('handles long input strings', { timeout: 10_000 }, () => {
      const repeatCount = 10_000;
      const inputString = `[${Array.from({ length: repeatCount }, () => '0').join(',')}]`;

      tree = parser.parse(inputString)!;
      expect(tree.rootNode.type).toBe('program');
      expect(tree.rootNode.firstChild!.firstChild!.namedChildCount).toBe(repeatCount);
    });

    it('can use the bash parser', { timeout: 5000 }, async () => {
      parser.setLanguage(await Language.load(languageURL('bash')));
      tree = parser.parse('FOO=bar echo <<EOF 2> err.txt > hello.txt \nhello${FOO}\nEOF')!;
      expect(tree.rootNode.toString()).toBe(
        '(program ' +
          '(redirected_statement ' +
          'body: (command ' +
          '(variable_assignment name: (variable_name) value: (word)) ' +
          'name: (command_name (word))) ' +
          'redirect: (heredoc_redirect (heredoc_start) ' +
          'redirect: (file_redirect descriptor: (file_descriptor) destination: (word)) ' +
          'redirect: (file_redirect destination: (word)) ' +
          '(heredoc_body ' +
          '(expansion (variable_name)) (heredoc_content)) (heredoc_end))))'
      );
    });

    it('can use the c++ parser', { timeout: 5000 }, async () => {
      parser.setLanguage(await Language.load(languageURL('cpp')));
      tree = parser.parse('const char *s = R"EOF(HELLO WORLD)EOF";')!;
      expect(tree.rootNode.toString()).toBe(
        '(translation_unit (declaration ' +
          '(type_qualifier) ' +
          'type: (primitive_type) ' +
          'declarator: (init_declarator ' +
          'declarator: (pointer_declarator declarator: (identifier)) ' +
          'value: (raw_string_literal delimiter: (raw_string_delimiter) (raw_string_content) (raw_string_delimiter)))))'
      );
    });

    it('can use the HTML parser', { timeout: 5000 }, async () => {
      parser.setLanguage(await Language.load(languageURL('html')));
      tree = parser.parse('<div><span><custom></custom></span></div>')!;
      expect(tree.rootNode.toString()).toBe(
        '(document (element (start_tag (tag_name)) (element (start_tag (tag_name)) ' +
          '(element (start_tag (tag_name)) (end_tag (tag_name))) (end_tag (tag_name))) (end_tag (tag_name))))'
      );
    });

    it('can use the python parser', { timeout: 5000 }, async () => {
      parser.setLanguage(await Language.load(languageURL('python')));
      tree = parser.parse('class A:\n  def b():\n    c()')!;
      expect(tree.rootNode.toString()).toBe(
        '(module (class_definition ' +
          'name: (identifier) ' +
          'body: (block ' +
          '(function_definition ' +
          'name: (identifier) ' +
          'parameters: (parameters) ' +
          'body: (block (expression_statement (call ' +
          'function: (identifier) ' +
          'arguments: (argument_list))))))))'
      );
    });

    it('can use the rust parser', { timeout: 5000 }, async () => {
      parser.setLanguage(await Language.load(languageURL('rust')));
      tree = parser.parse('const x: &\'static str = r###"hello"###;')!;
      expect(tree.rootNode.toString()).toBe(
        '(source_file (const_item ' +
          'name: (identifier) ' +
          'type: (reference_type (lifetime (identifier)) type: (primitive_type)) ' +
          'value: (raw_string_literal (string_content))))'
      );
    });

    it('can use the typescript parser', { timeout: 5000 }, async () => {
      parser.setLanguage(await Language.load(languageURL('typescript')));
      tree = parser.parse('a()\nb()\n[c]')!;
      expect(tree.rootNode.toString()).toBe(
        '(program ' +
          '(expression_statement (call_expression function: (identifier) arguments: (arguments))) ' +
          '(expression_statement (subscript_expression ' +
          'object: (call_expression ' +
          'function: (identifier) ' +
          'arguments: (arguments)) ' +
          'index: (identifier))))'
      );
    });

    it('can use the tsx parser', { timeout: 5000 }, async () => {
      parser.setLanguage(await Language.load(languageURL('tsx')));
      tree = parser.parse('a()\nb()\n[c]')!;
      expect(tree.rootNode.toString()).toBe(
        '(program ' +
          '(expression_statement (call_expression function: (identifier) arguments: (arguments))) ' +
          '(expression_statement (subscript_expression ' +
          'object: (call_expression ' +
          'function: (identifier) ' +
          'arguments: (arguments)) ' +
          'index: (identifier))))'
      );
    });

    it('parses only the text within the `includedRanges` if they are specified', () => {
      const sourceCode = '<% foo() %> <% bar %>';

      const start1 = sourceCode.indexOf('foo');
      const end1 = start1 + 5;
      const start2 = sourceCode.indexOf('bar');
      const end2 = start2 + 3;

      const tree = parser.parse(sourceCode, {
        includedRanges: [
          {
            startIndex: start1,
            endIndex: end1,
            startPosition: { row: 0, column: start1 },
            endPosition: { row: 0, column: end1 },
          },
          {
            startIndex: start2,
            endIndex: end2,
            startPosition: { row: 0, column: start2 },
            endPosition: { row: 0, column: end2 },
          },
        ],
      })!;

      expect(tree.rootNode.toString()).toBe(
        '(program ' +
          '(expression_statement (call_expression function: (identifier) arguments: (arguments))) ' +
          '(expression_statement (identifier)))'
      );
    });

    it('preserves supplementary-plane identifiers across buffer and callback chunk boundaries', () => {
      parser.setLanguage(Python);
      for (const identifier of ['𐐀', '𝒜']) {
        for (const padLength of [5116, 5117, 5118]) {
          const source = `#${' '.repeat(padLength)}\n${identifier} = 1\n`;
          for (const input of [
            source,
            (index: number) => source.slice(index, index + 6000),
            (index: number) => source.slice(index, index + 1),
          ]) {
            const tree = parser.parse(input)!;
            expect(tree.rootNode.hasError).toBe(false);
            expect(tree.rootNode.toString()).toBe(
              '(module (comment) (expression_statement (assignment left: (identifier) right: (integer))))'
            );
            expect(tree.rootNode.namedChild(1)?.namedChild(0)?.namedChild(0)?.text).toBe(identifier);
            tree.delete();
          }
        }
      }
    });

    it('does not cancel when a JavaScript callback returns a truthy non-boolean', () => {
      parser.setLanguage(JSON);
      let calls = 0;
      const tree = parser.parse('[' + '0,'.repeat(1000) + '0]', {
        // @ts-expect-error JavaScript callbacks can return values outside the TypeScript contract.
        progressCallback: () => ++calls,
      });
      expect(calls).toBeGreaterThan(0);
      expect(tree).not.toBeNull();
    });

    it('accepts ambiguous TypeScript input within the progress budget', async () => {
      const typescript = await Language.load(languageURL('typescript'));
      parser.setLanguage(typescript);
      let calls = 0;
      const tree = parser.parse('f<'.repeat(5000), { progressCallback: () => ++calls > 8000 });
      expect(tree).not.toBeNull();
      expect(tree?.rootNode.hasError).toBe(true);
      expect(calls).toBeLessThan(8000);
      tree?.delete();
    });

    it('parses with a timeout', { timeout: 5000 }, () => {
      parser.setLanguage(JSON);

      const startTime = performance.now();
      let currentByteOffset = 0;
      const progressCallback = (state: ParseState): boolean => {
        expect(state.currentOffset).toBeGreaterThanOrEqual(currentByteOffset);
        currentByteOffset = state.currentOffset;

        if (performance.now() - startTime > 1) {
          return true;
        }
        return false;
      };

      expect(parser.parse((offset) => (offset === 0 ? '[' : ',0'), { progressCallback })).toBeNull();
    });

    it('times out when an error is detected', { timeout: 5000 }, () => {
      parser.setLanguage(JSON);

      let offset = 0;
      const erroneousCode = '!,';
      const progressCallback = (state: ParseState): boolean => {
        offset = state.currentOffset;
        return state.hasError;
      };

      const tree = parser.parse(
        (offset) => {
          if (offset === 0) return '[';
          if (offset >= 1 && offset < 1000) return '0,';
          return erroneousCode;
        },
        { progressCallback }
      );

      // The callback is called at the end of parsing, however, what we're asserting here is that
      // parsing ends immediately as the error is detected. This is verified by checking the offset
      // of the last byte processed is the length of the erroneous code we inserted, aka, 1002, or
      // 1000 + the length of the erroneous code. Note that in this Wasm test, we multiply the offset
      // by 2 because JavaScript strings are UTF-16 encoded.
      expect(offset).toBe((1000 + erroneousCode.length) * 2);
      expect(tree).toBeNull();
    });

    it('tracks operation count and cancels cleanly when maxOperations is exceeded', () => {
      parser.setLanguage(JavaScript);
      tree = parser.parse('const first = 1; const second = 2;')!;
      const smallParseOperations = parser.lastParseOperations;
      expect(smallParseOperations).toBeGreaterThan(0);
      tree.delete();
      tree = null;

      expect(parser.parse('const x = ' + '[1,'.repeat(2000) + '];', { maxOperations: 20 })).toBeNull();
      expect(parser.lastParseOperations).toBeGreaterThan(20);

      tree = parser.parse('const recovered = "🚀";')!;
      expect(tree.rootNode.hasError).toBe(false);
      expect(tree.rootNode.descendantsOfType('string')[0]?.text).toBe('"🚀"');
      expect(parser.lastParseOperations).toBeGreaterThan(0);
    });

    it('bounds lexical scanning of single huge tokens and error runs under maxOperations', () => {
      parser.setLanguage(JavaScript);
      const shortTree = parser.parse('a'.repeat(100))!;
      const shortOps = parser.lastParseOperations;
      shortTree.delete();

      const longTree = parser.parse('a'.repeat(64_000))!;
      expect(parser.lastParseOperations).toBeGreaterThan(shortOps + 900);
      longTree.delete();

      for (const source of [
        'a'.repeat(500_000),
        `"${'x'.repeat(500_000)}"`,
        `\`${'t'.repeat(500_000)}\``,
        '§'.repeat(100_000),
      ]) {
        expect(parser.parse(source, { maxOperations: 5 })).toBeNull();
        expect(parser.lastParseOperations).toBe(6);
      }

      tree = parser.parse('const afterLexCancel = 42;')!;
      expect(tree.rootNode.hasError).toBe(false);
    });

    it('reports consistent operation counts across options and retains counts when callbacks throw', () => {
      parser.setLanguage(JavaScript);
      tree = parser.parse('let x = 1;')!;
      const measured = parser.lastParseOperations;
      tree.delete();

      tree = parser.parse('let x = 1;', { maxOperations: measured })!;
      expect(tree).not.toBeNull();
      expect(parser.lastParseOperations).toBe(measured);
      tree.delete();
      tree = null;

      expect(parser.parse('let x = 1;', { maxOperations: measured - 1 })).toBeNull();
      expect(parser.lastParseOperations).toBe(measured);

      const source = 'let a = 1;'.repeat(500);
      expect(() =>
        parser.parse(source, {
          progressCallback() {
            throw new Error('stop-ordinary');
          },
        })
      ).toThrow('stop-ordinary');
      expect(parser.lastParseOperations).toBeGreaterThan(0);
      parser.reset();

      expect(() =>
        parser.parse(source, {
          maxMemoryBytes: 64 * 1024 * 1024,
          progressCallback() {
            throw new Error('stop-limited');
          },
        })
      ).toThrow('stop-limited');
      expect(parser.lastParseOperations).toBeGreaterThan(0);

      let chunkCalls = 0;
      expect(() =>
        parser.parse((index) => {
          chunkCalls++;
          if (chunkCalls > 3) throw new Error('stop-input');
          return index < 300 ? 'let a = 1;'.repeat(10) : '';
        })
      ).toThrow('stop-input');
      expect(parser.lastParseOperations).toBeGreaterThan(0);
      parser.reset();
    });
  });
});
