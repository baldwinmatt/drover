// Puppeteer's EventEmitter does not await listeners. Catch rejections here so
// the suite can finish its normal cleanup before reporting the original error.
export function guardRequest(errors, listener) {
 return async request => {
  try {return await listener(request);}
  catch(error) {
   errors.push(String(error.stack??error));
   try {if(!request.isInterceptResolutionHandled())await request.abort('failed');}
   catch(abortError) {errors.push('Failed to release intercepted request: '+String(abortError));}
  }
 };
}
