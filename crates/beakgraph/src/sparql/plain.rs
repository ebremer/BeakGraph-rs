//! A query over triples in memory - the metadata of a directory an endpoint
//! serves - evaluated by `spareval` alone, but stopped as one over a store
//! is: each term copied a step, a text no longer than a term may be (see
//! `limits`), and what would go on without a step made to take some (see
//! `steps`).

use oxrdf as ox;
use spareval::{ExpressionTerm, InternalQuad, QueryEvaluator, QueryResults, QueryableDataset};
use spargebra::Query;

use super::{Cancellation, guarded, limits, query_error, steps, text_of};
use crate::Result;

/// `query` over `dataset`, its results handed to `then` within the call:
/// `cancel` stops what it computes until that returns.
pub(crate) fn evaluate<'a, R>(
    dataset: &'a ox::Dataset,
    mut query: Query,
    cancel: &Cancellation,
    then: impl FnOnce(Result<QueryResults<'a>>) -> R,
) -> R {
    let _watching = limits::within(cancel);
    then(
        crate::remote::caught(|| {
            let replaces = steps::query(&mut query)?;
            let evaluator = QueryEvaluator::new().with_cancellation_token(cancel.token());
            let evaluator = if replaces { steps::with_functions(evaluator) } else { evaluator };
            evaluator.prepare(&query).execute(Counted(dataset)).map_err(query_error)
        })
        .map(guarded),
    )
}

/// The triples, as `spareval` reads them itself.
struct Counted<'a>(&'a ox::Dataset);

type Read<'a> = <&'a ox::Dataset as QueryableDataset<'a>>::InternalTerm;
type Failure<'a> = <&'a ox::Dataset as QueryableDataset<'a>>::Error;

/// A term of them, or one a query made, a copy of which is a step.
#[derive(PartialEq, Eq, Hash)]
struct Node<'a>(Read<'a>);

impl Clone for Node<'_> {
    fn clone(&self) -> Self {
        limits::step();
        if let ox::TermRef::Literal(l) = ox::TermRef::from(&self.0) {
            limits::text(l.value().len());
        }
        Node(self.0.clone())
    }
}

impl<'a> QueryableDataset<'a> for Counted<'a> {
    type InternalTerm = Node<'a>;
    type Error = Failure<'a>;

    fn internal_quads_for_pattern(
        &self,
        subject: Option<&Node<'a>>,
        predicate: Option<&Node<'a>>,
        object: Option<&Node<'a>>,
        graph_name: Option<Option<&Node<'a>>>,
    ) -> impl Iterator<Item = std::result::Result<InternalQuad<Node<'a>>, Self::Error>> + use<'a> {
        let quads = self.0.internal_quads_for_pattern(
            subject.map(|n| &n.0),
            predicate.map(|n| &n.0),
            object.map(|n| &n.0),
            graph_name.map(|g| g.map(|n| &n.0)),
        );
        quads.map(|quad| {
            quad.map(|q| InternalQuad {
                subject: Node(q.subject),
                predicate: Node(q.predicate),
                object: Node(q.object),
                graph_name: q.graph_name.map(Node),
            })
        })
    }

    fn internalize_term(&self, term: ox::Term) -> std::result::Result<Node<'a>, Self::Error> {
        self.0.internalize_term(term).map(Node)
    }

    fn externalize_term(&self, term: Node<'a>) -> std::result::Result<ox::Term, Self::Error> {
        self.0.externalize_term(term.0)
    }

    fn internalize_expression_term(&self, term: ExpressionTerm) -> std::result::Result<Node<'a>, Self::Error> {
        let text = text_of(&term);
        limits::made(text);
        limits::text(text);
        self.0.internalize_expression_term(term).map(Node)
    }
}
