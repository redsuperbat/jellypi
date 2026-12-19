//! A bounded LRU of decoded images, so browsing a large library on a
//! Raspberry Pi doesn't keep every poster resident in RAM and GPU memory.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    App, AppContext, Context, ElementId, Entity, ImageCache, ImageCacheError, ImageCacheItem,
    ImageCacheProvider, RenderImage, Resource, Window, hash,
};

pub fn lru_image_cache(id: impl Into<ElementId>, max_items: usize) -> LruCacheProvider {
    LruCacheProvider {
        id: id.into(),
        max_items,
    }
}

pub struct LruCacheProvider {
    id: ElementId,
    max_items: usize,
}

impl ImageCacheProvider for LruCacheProvider {
    fn provide(&mut self, window: &mut Window, cx: &mut App) -> gpui::AnyImageCache {
        window
            .with_global_id(self.id.clone(), |global_id, window| {
                window.with_element_state::<Entity<LruCache>, _>(global_id, |cache, _window| {
                    let cache = cache
                        .filter(|cache| cache.read(cx).max_items == self.max_items)
                        .unwrap_or_else(|| cx.new(|cx| LruCache::new(self.max_items, cx)));
                    (cache.clone(), cache)
                })
            })
            .into()
    }
}

pub struct LruCache {
    max_items: usize,
    /// Most recently used first.
    usages: Vec<u64>,
    cache: HashMap<u64, ImageCacheItem>,
}

impl LruCache {
    fn new(max_items: usize, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            for (_, item) in std::mem::take(&mut this.cache) {
                if let Some(Ok(image)) = item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        Self {
            max_items,
            usages: Vec::with_capacity(max_items),
            cache: HashMap::with_capacity(max_items),
        }
    }
}

impl ImageCache for LruCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(resource);

        if let Some(item) = self.cache.get_mut(&key) {
            if let Some(ix) = self.usages.iter().position(|k| *k == key) {
                self.usages.remove(ix);
            }
            self.usages.insert(0, key);
            return item.use_image(window);
        }

        if self.usages.len() >= self.max_items
            && let Some(oldest) = self.usages.pop()
            && let Some(item) = self.cache.remove(&oldest)
            && let Some(Ok(image)) = item.get()
        {
            cx.drop_image(image, Some(window));
        }

        let item = ImageCacheItem::new(resource, cx);
        let result = item.use_image(window);
        self.cache.insert(key, item);
        self.usages.insert(0, key);
        result
    }
}
