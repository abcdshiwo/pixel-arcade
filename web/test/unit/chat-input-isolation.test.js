import assert from 'node:assert/strict'
import test from 'node:test'
import { isEditableEventTarget } from '../../src/utils/editableTarget.js'

test('isEditableEventTarget identifies form inputs, textareas, selects, and contenteditable nodes', () => {
  assert.equal(isEditableEventTarget(null), false)
  assert.equal(isEditableEventTarget({ tagName: 'CANVAS' }), false)
  assert.equal(isEditableEventTarget({ tagName: 'INPUT' }), true)
  assert.equal(isEditableEventTarget({ tagName: 'INPUT', type: 'text' }), true)
  assert.equal(isEditableEventTarget({ tagName: 'INPUT', type: 'search' }), true)
  assert.equal(isEditableEventTarget({ tagName: 'INPUT', type: 'range' }), false)
  assert.equal(isEditableEventTarget({ tagName: 'INPUT', type: 'checkbox' }), false)
  assert.equal(isEditableEventTarget({ tagName: 'INPUT', type: 'file' }), false)
  assert.equal(isEditableEventTarget({ tagName: 'BUTTON' }), false)
  assert.equal(isEditableEventTarget({ tagName: 'textarea' }), true)
  assert.equal(isEditableEventTarget({ tagName: 'SELECT' }), true)
  assert.equal(isEditableEventTarget({ tagName: 'DIV', isContentEditable: true }), true)
  assert.equal(
    isEditableEventTarget({
      tagName: 'SPAN',
      closest: (selector) => (selector.includes('contenteditable') ? {} : null),
    }),
    true,
  )
})
