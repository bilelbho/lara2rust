<?php

use App\Http\Controllers\CommentController;
use App\Http\Controllers\DashboardController;
use App\Http\Controllers\PostController;
use App\Http\Controllers\ProfileController;
use Illuminate\Support\Facades\Route;

Route::get('/', function () {
    return view('welcome');
});

Route::get('/dashboard', DashboardController::class)
    ->middleware(['auth', 'verified'])
    ->name('dashboard');

Route::middleware('auth')->group(function () {
    Route::get('/profile', [ProfileController::class, 'edit'])->name('profile.edit');
    Route::patch('/profile', [ProfileController::class, 'update'])->name('profile.update');

    Route::resource('posts', PostController::class)->except(['index', 'show']);
    Route::post('/posts/{post}/comments', [CommentController::class, 'store'])
        ->middleware('throttle:10,1')
        ->name('comments.store');
});

Route::resource('posts', PostController::class)->only(['index', 'show']);

Route::get('/about', fn () => Inertia::render('About'));

Route::get('/feed.xml', function () {
    $posts = \App\Models\Post::published()->latest()->take(20)->get();

    return response()->view('feed', compact('posts'))->header('Content-Type', 'application/xml');
})->name('feed');

require __DIR__.'/auth.php';
