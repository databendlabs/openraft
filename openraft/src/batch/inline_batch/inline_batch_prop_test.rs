//! A property test of [`InlineBatch`] against a `Vec`, under the sequence contract of
//! [`Batch`]: every item is kept, duplicates included, in the order it arrived.

use proptest::collection::vec;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::strategy::Just;
use proptest::strategy::Strategy;

use super::InlineBatch;
use crate::batch::Batch;

/// An operation on a batch, which the model repeats on a `Vec`.
#[derive(Debug, Clone)]
enum Op {
    /// Replace the batch with one that [`Batch::of`] collects from these items.
    Collect(Vec<u8>),

    /// Append these items with [`Extend::extend`].
    Extend(Vec<u8>),

    /// Replace the batch with a clone of it.
    Clone,

    /// Consume the batch with [`IntoIterator::into_iter`] and collect its items into a new one.
    Recollect,
}

/// Items for one operation: mostly up to three, to cross the single inline slot, sometimes up to
/// 40. Their values repeat often.
fn items() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![3 => vec(0u8..4, 0..=3), 1 => vec(0u8..4, 0..=40)]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => items().prop_map(Op::Collect),
        3 => items().prop_map(Op::Extend),
        1 => Just(Op::Clone),
        1 => Just(Op::Recollect),
    ]
}

proptest! {
    /// After each operation, `as_ref()`, `len()`, `is_empty()` and `last()` of an `InlineBatch`
    /// agree with a `Vec` that received the same operations, and in the end, `into_iter()` yields
    /// the items of the `Vec` in order.
    #[test]
    fn prop_inline_batch_keeps_items_as_a_vec_does(ops in vec(op(), 0..20)) {
        let mut batch = InlineBatch::<u8>::of([]);
        let mut model = Vec::new();

        for op in ops {
            match op {
                Op::Collect(items) => {
                    batch = InlineBatch::of(items.clone());
                    model = items;
                }
                Op::Extend(items) => {
                    batch.extend(items.clone());
                    model.extend(items);
                }
                Op::Clone => {
                    let clone = batch.clone();
                    prop_assert_eq!(&clone, &batch);
                    batch = clone;
                }
                Op::Recollect => batch = batch.into_iter().collect(),
            }

            // Read the model through its slice: `Vec` is a `Batch` too, so with the trait in scope,
            // `model.last()` would call `Batch::last()`, the method under test.
            let items = model.as_slice();
            prop_assert_eq!(batch.as_ref(), items);
            prop_assert_eq!(Batch::len(&batch), items.len());
            prop_assert_eq!(Batch::is_empty(&batch), items.is_empty());
            prop_assert_eq!(Batch::last(&batch), items.last());
        }

        prop_assert_eq!(batch.into_iter().collect::<Vec<_>>(), model);
    }
}
