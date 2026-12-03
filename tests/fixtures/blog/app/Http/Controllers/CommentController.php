<?php

namespace App\Http\Controllers;

use App\Models\Post;
use Illuminate\Http\Request;

class CommentController extends Controller
{
    public function store(Request $request, Post $post)
    {
        $validated = $request->validate([
            'body' => 'required|string|max:2000',
        ]);

        $post->comments()->create([
            ...$validated,
            'user_id' => $request->user()?->id,
            'ip_address' => $request->ip(),
        ]);

        return back();
    }
}
