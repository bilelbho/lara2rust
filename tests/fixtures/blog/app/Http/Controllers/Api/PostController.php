<?php

namespace App\Http\Controllers\Api;

use App\Http\Controllers\Controller;
use App\Http\Requests\StorePostRequest;
use App\Models\Post;

class PostController extends Controller
{
    public function index()
    {
        return Post::published()->latest()->paginate();
    }

    public function store(StorePostRequest $request)
    {
        return Post::create($request->validated());
    }

    public function show(Post $post)
    {
        return $post;
    }

    public function update(StorePostRequest $request, Post $post)
    {
        $post->update($request->validated());

        return $post;
    }

    public function destroy(Post $post)
    {
        $post->delete();

        return response()->noContent();
    }
}
