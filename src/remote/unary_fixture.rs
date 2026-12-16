use std::future::{ready, Ready};
use tonic::{server, Request, Response, Status};

pub(crate) struct Unary<F>(pub(crate) F);
impl<I, O, F: FnMut(I) -> O> server::UnaryService<I> for Unary<F> {
    type Response = O;
    type Future = Ready<Result<Response<O>, Status>>;
    fn call(&mut self, req: Request<I>) -> Self::Future {
        ready(Ok(Response::new((self.0)(req.into_inner()))))
    }
}
